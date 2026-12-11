//! クイックスタイル (Quick Styles): the Nakama Dock's built-in stroke chips and the user's
//! saved style stack, kept in the global preferences so switching workspaces/rooms never
//! forgets them.
//!
//! The host stores the serialized [`MangaQuickStylesConfig`] under a global `Preferences`
//! branch (like `color_panel` / `dialogs`), not inside `panel_layout`: the dock layout is
//! rewritten wholesale by the shell every frame, while the quick styles must survive
//! workspace and room switches exactly as Photoshop's styles library does.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// `panel_layout`/prefs key name (kept for the old files that carried the dock config).
/// The quick styles live under their own global preferences branch, see [`PREF_KEY`].
pub const CONFIG_KEY: &str = "nakamaQuickStyles";

/// The global preferences branch the host persists [`MangaQuickStylesConfig`] under.
pub const PREF_KEY: &str = "mangaQuickStyles";

/// Range the stroke width is clamped to (px). The chip carries `1.0..=200.0`; the popover
/// slider only reaches 64, the numeric field up to 200.
pub const WIDTH_MIN: f32 = 1.0;
pub const WIDTH_MAX: f32 = 200.0;

fn default_true() -> bool {
    true
}

fn default_width() -> f32 {
    6.0
}

/// One saved effect stack, serialized in the `layer.layerStyle.replace` format:
/// `{"effects":[{kind, params…}, …]}`. An empty list clears the layer style.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MangaQuickStyleChip {
    /// Display name (`Чёрная обводка` / `Белая обводка` for the built-ins).
    pub name: String,
    /// The `layer.layerStyle.replace` body (`{"effects":[…]}`) this chip applies.
    #[serde(rename = "replace")]
    pub replace: Value,
    /// The stroke width in px (`1.0..=200.0`); only meaningful for the built-in stroke
    /// chips, stored so the popover slider keeps the last adjusted width.
    #[serde(default = "default_width")]
    pub width_px: f32,
    /// The built-in chips are the two defaults that reappear after `Reset`; user chips are
    /// saved with `builtin: false`.
    #[serde(default = "default_true")]
    pub builtin: bool,
}

impl MangaQuickStyleChip {
    /// A stroke effect in `layer.layerStyle.replace` form with the given hex colour and
    /// width. Position `outside`, blend `Normal`, opacity 100, matching the manga defaults.
    pub fn stroke(name: impl Into<String>, color: &str, width_px: f32) -> Self {
        Self {
            name: name.into(),
            replace: json!({"effects": [{"kind": "stroke", "params": {
                "size": clamp_width(width_px),
                "position": "outside",
                "blend": "Normal",
                "opacity": 100,
                "color": color,
            }}]}),
            width_px: clamp_width(width_px),
            builtin: true,
        }
    }

    /// The `replace` body with `width_px` applied to the first stroke effect it carries
    /// (every built-in chip is a stroke; a saved user chip that isn't one keeps its stack).
    pub fn with_width(&self, width_px: f32) -> Self {
        let width_px = clamp_width(width_px);
        let mut chip = self.clone();
        chip.width_px = width_px;
        if let Some(effects) = chip.replace.get_mut("effects").and_then(Value::as_array_mut)
            && let Some(first) = effects.first_mut()
            && first.get("kind").and_then(Value::as_str) == Some("stroke")
            && let Some(params) = first.get_mut("params").and_then(Value::as_object_mut)
        {
            params.insert("size".into(), json!(width_px));
        }
        chip
    }
}

/// The full quick styles configuration, loaded from the global prefs branch.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MangaQuickStylesConfig {
    /// The chips in display order (built-ins first, then the user's).
    pub chips: Vec<MangaQuickStyleChip>,
    /// The built-in chips were rebuilt once; a user who deleted them keeps them gone.
    #[serde(default = "default_true")]
    pub seeded: bool,
}

/// Clamp a stroke width into the config's range (`1.0..=200.0`); NaN to the default 6.
pub fn clamp_width(width_px: f32) -> f32 {
    if width_px.is_nan() { 6.0 } else { width_px.clamp(WIDTH_MIN, WIDTH_MAX) }
}

impl MangaQuickStylesConfig {
    /// The built-in chips in their default order.
    pub fn builtins() -> Vec<MangaQuickStyleChip> {
        vec![MangaQuickStyleChip::stroke("Чёрная обводка", "#000000", 6.0), MangaQuickStyleChip::stroke("Белая обводка", "#FFFFFF", 6.0)]
    }

    /// The config a fresh install starts from: the two built-in stroke chips.
    pub fn seeded() -> Self {
        Self { chips: Self::builtins(), seeded: true }
    }

    /// Sanitize values an older or hand-edited preference file may carry: widths are
    /// clamped, a chip without an `effects` array becomes an explicit clear (applying it
    /// removes the layer style rather than failing), and a repeated name keeps its first
    /// occurrence. A config that was never seeded gets the two built-in strokes.
    pub fn sanitized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut chips = Vec::with_capacity(self.chips.len());
        for mut chip in self.chips.drain(..) {
            if !seen.insert(chip.name.clone()) {
                continue;
            }
            if chip.replace.get("effects").and_then(Value::as_array).is_none() {
                chip.replace = json!({"effects": []});
            }
            chip.width_px = clamp_width(chip.width_px);
            chips.push(chip);
        }
        self.chips = chips;
        if !self.seeded {
            // Old files (and a fresh default) get the two built-in strokes; once the flag is
            // set, a user who deleted them keeps them gone. Prepared in reverse so the
            // `insert(0, …)` loop keeps the black chip before the white one.
            let mut builtins = Self::builtins();
            builtins.reverse();
            for builtin in builtins {
                if !self.chips.iter().any(|c| c.builtin && c.name == builtin.name) {
                    self.chips.insert(0, builtin);
                }
            }
            self.seeded = true;
        }
        self
    }

    /// The chip named `name` (by identity: the built-in strokes are the two defaults).
    pub fn find(&self, name: &str) -> Option<&MangaQuickStyleChip> {
        self.chips.iter().find(|c| c.name == name)
    }

    /// Saves the current layer's effect stack as a user chip; `name` must be unique.
    /// Returns `false` when the name is taken or the replace body is not an object.
    pub fn add_user_chip(&mut self, name: String, replace: Value) -> bool {
        if name.trim().is_empty() || self.chips.iter().any(|c| c.name == name) {
            return false;
        }
        if replace.get("effects").and_then(Value::as_array).is_none() {
            return false;
        }
        self.chips.push(MangaQuickStyleChip { name, replace, width_px: 6.0, builtin: false });
        true
    }

    /// Renames a user chip (`false` when the name is taken or the chip is built-in).
    pub fn rename_user_chip(&mut self, from: &str, to: String) -> bool {
        if from == to {
            return true;
        }
        if to.trim().is_empty() || self.chips.iter().any(|c| c.name == to) {
            return false;
        }
        let Some(chip) = self.chips.iter_mut().find(|c| c.name == from && !c.builtin) else { return false };
        chip.name = to;
        true
    }

    /// Removes a user chip; built-ins are never deleted (the caller hides them if needed).
    pub fn remove_user_chip(&mut self, name: &str) -> bool {
        let before = self.chips.len();
        self.chips.retain(|c| c.name != name || c.builtin);
        self.chips.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_default_has_no_chips_until_seeded() {
        let default = MangaQuickStylesConfig::default();
        assert_eq!(default.chips.len(), 0);
        assert!(!default.seeded);
    }

    #[test]
    fn serde_round_trip_preserves_chips_widths_and_builtin_flags() {
        let mut config = MangaQuickStylesConfig::seeded();
        assert!(config.add_user_chip("Профиль".into(), json!({"effects": [{"kind": "dropShadow", "params": {"size": 3}}]})));
        let json = serde_json::to_string(&config).unwrap();
        let back: MangaQuickStylesConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, config);
        let stroke = &back.chips[0];
        assert!(stroke.builtin);
        assert_eq!(stroke.width_px, 6.0);
        assert_eq!(stroke.name, "Чёрная обводка");
        assert_eq!(stroke.replace["effects"][0]["kind"], "stroke");
        assert_eq!(stroke.replace["effects"][0]["params"]["size"], 6.0);
    }

    #[test]
    fn empty_json_loads_as_default_and_sanitized_seeds_builtins() {
        // `{}` from an old file arrives with `seeded` already true through the field default,
        // so sanitized() keeps the user's (empty) list rather than re-seeding.
        let empty: MangaQuickStylesConfig = serde_json::from_str("{}").unwrap();
        assert!(empty.seeded, "an absent flag reads as true, like an up-to-date file");
        assert_eq!(empty.chips.len(), 0);
        let clean = empty.sanitized();
        assert!(clean.seeded);
        assert_eq!(clean.chips.len(), 0, "a file that never seeded stays empty: the user deleted them");
        // A fresh default (never seeded) gets the two built-ins.
        let fresh = MangaQuickStylesConfig::default().sanitized();
        assert!(fresh.seeded);
        assert_eq!(fresh.chips.len(), 2);
        assert!(fresh.chips.iter().all(|c| c.builtin));
        assert_eq!(fresh.chips[0].width_px, 6.0);
        assert_eq!(fresh.chips[1].replace["effects"][0]["params"]["color"], "#FFFFFF");
    }

    #[test]
    fn widths_clamp_to_the_config_range() {
        assert_eq!(clamp_width(0.0), 1.0);
        assert_eq!(clamp_width(-3.0), 1.0);
        assert_eq!(clamp_width(200.0), 200.0);
        assert_eq!(clamp_width(201.0), 200.0);
        assert_eq!(clamp_width(f32::NAN), 6.0);
        assert_eq!(clamp_width(f32::INFINITY), 200.0);
        assert_eq!(MangaQuickStyleChip::stroke("x", "#000000", 500.0).width_px, 200.0);
    }

    #[test]
    fn with_width_updates_the_stroke_param_and_keeps_other_chips() {
        let chip = MangaQuickStyleChip::stroke("Белая обводка", "#FFFFFF", 6.0);
        let wider = chip.with_width(34.0);
        assert_eq!(wider.width_px, 34.0);
        assert_eq!(wider.replace["effects"][0]["params"]["size"], 34.0);
        assert_eq!(wider.replace["effects"][0]["params"]["color"], "#FFFFFF", "the colour survives");
        assert_eq!(chip.width_px, 6.0, "the original is untouched");
        let shadow = MangaQuickStyleChip {
            name: "Тень".into(),
            replace: json!({"effects": [{"kind": "dropShadow", "params": {"size": 3}}]}),
            width_px: 8.0,
            builtin: false,
        };
        assert_eq!(shadow.with_width(20.0).replace, shadow.replace, "a non-stroke chip keeps its stack");
    }

    #[test]
    fn user_chips_add_rename_and_remove_without_touching_builtins() {
        let mut config = MangaQuickStylesConfig::seeded();
        assert!(config.add_user_chip("Мой стиль".into(), json!({"effects": [{"kind": "stroke", "params": {"size": 2}}]})));
        assert!(!config.add_user_chip("Мой стиль".into(), json!({"effects": []})), "duplicate name");
        assert!(!config.add_user_chip("  ".into(), json!({"effects": []})), "blank name");
        assert!(!config.add_user_chip("Плохой".into(), json!({"nope": 1})), "bad replace body");
        assert!(config.rename_user_chip("Мой стиль", "Любимый".into()));
        assert!(!config.rename_user_chip("Чёрная обводка", "Нельзя".into()), "built-ins can't be renamed");
        assert!(!config.rename_user_chip("Любимый", "Белая обводка".into()), "a name taken by a built-in");
        assert!(config.remove_user_chip("Любимый"));
        assert!(!config.remove_user_chip("Чёрная обводка"), "built-ins are never removed");
        assert_eq!(config.chips.len(), 2, "only the two built-ins remain");
    }

    #[test]
    fn sanitized_drops_duplicate_builtins_and_bad_chips() {
        let raw = MangaQuickStylesConfig {
            chips: vec![
                MangaQuickStyleChip::stroke("Чёрная обводка", "#000000", 400.0),
                MangaQuickStyleChip { name: "Чёрная обводка".into(), replace: json!({"effects": []}), width_px: 6.0, builtin: true },
                MangaQuickStyleChip { name: "noise".into(), replace: json!({"x": 1}), width_px: f32::NAN, builtin: false },
            ],
            seeded: true,
        };
        let clean = raw.sanitized();
        assert_eq!(clean.chips.len(), 2, "the duplicate and the bad chip are dropped");
        assert_eq!(clean.chips[0].width_px, 200.0, "out-of-range width clamps");
        assert_eq!(clean.chips[1].replace, json!({"effects": []}), "a chip without an effects list clears");
    }
}
