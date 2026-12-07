//! Manga Rooms: simplified layout presets for the manga workflow.
//!
//! `Free` is the passive zero room: it never touches the user's layout by itself and it restores
//! the snapshot taken when a preset room was first entered. The four presets keep `Layers`
//! visible, open the Manga group on the tab the stage needs and hide the panels that only take
//! canvas space. Switching between presets keeps the original snapshot: only the first entry
//! from `Free` saves the user's own arrangement.
//!
//! The module is plain state: the desktop seam maps [`MangaRoomLayout`] to `Panels` / `DockTabs`
//! in the legacy dock and to `Workspace` commands when craft-ui's docking is active.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// `panel_layout` key the host persists [`MangaRoomState`] under.
pub const ROOM_KEY: &str = "mangaRoom";

/// A simplified manga workflow room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MangaRoom {
    /// The user's own layout; no preset is active.
    #[default]
    Free,
    /// Clean line art: only the Layers stack and the canvas.
    Clean,
    /// TypeR Manga / typesetting.
    Typeset,
    /// SFX lettering and screentones.
    SfxAndTones,
    /// Final print preparation: the Pages overview.
    PrintPrep,
}

impl MangaRoom {
    /// Every room in chip order.
    pub const ALL: [MangaRoom; 5] =
        [MangaRoom::Free, MangaRoom::Clean, MangaRoom::Typeset, MangaRoom::SfxAndTones, MangaRoom::PrintPrep];

    /// Whether this room is one of the four layout presets.
    pub fn is_preset(self) -> bool {
        self != MangaRoom::Free
    }

    /// Stable preference key (also the serde name).
    pub fn key(self) -> &'static str {
        match self {
            MangaRoom::Free => "free",
            MangaRoom::Clean => "clean",
            MangaRoom::Typeset => "typeset",
            MangaRoom::SfxAndTones => "sfxAndTones",
            MangaRoom::PrintPrep => "printPrep",
        }
    }
}

/// The dock groups a room controls. `Layers` is never hidden by a preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MangaRoomPanels {
    pub layers: bool,
    pub color: bool,
    pub properties: bool,
    pub character: bool,
    pub navigator: bool,
    pub history: bool,
    pub manga: bool,
    pub brushes: bool,
}

impl Default for MangaRoomPanels {
    fn default() -> Self {
        Self { layers: true, color: true, properties: true, character: true, navigator: true, history: true, manga: true, brushes: true }
    }
}

/// The user layout a room is built from and restores.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MangaRoomLayout {
    pub panels: MangaRoomPanels,
    /// Panel id active in the Manga group (`typesetter`, `sfx`, `pages`, вЂ¦).
    pub manga_tab: Option<String>,
}

impl MangaRoomLayout {
    /// The preset layout applied on top of the user's `base` snapshot.
    ///
    /// `Layers` is forced visible for every room, including `Clean`.
    pub fn for_room(room: MangaRoom, base: &MangaRoomLayout) -> MangaRoomLayout {
        let mut out = base.clone();
        out.panels.layers = true;
        match room {
            MangaRoom::Free => {}
            MangaRoom::Clean => {
                out.panels.color = false;
                out.panels.properties = false;
                out.panels.character = false;
                out.panels.navigator = false;
                out.panels.history = false;
                out.panels.manga = false;
                out.panels.brushes = false;
                out.manga_tab = None;
            }
            MangaRoom::Typeset => {
                out.panels.manga = true;
                out.manga_tab = Some("typesetter".to_owned());
            }
            MangaRoom::SfxAndTones => {
                out.panels.manga = true;
                out.manga_tab = Some("sfx".to_owned());
                out.panels.color = false;
                out.panels.properties = false;
                out.panels.navigator = false;
                out.panels.history = false;
            }
            MangaRoom::PrintPrep => {
                out.panels.manga = true;
                out.manga_tab = Some("pages".to_owned());
            }
        }
        out
    }
}

/// Persistent room state plus the in-memory snapshot of the user's layout.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MangaRoomState {
    pub active: MangaRoom,
    /// Optional per-room custom workspace layouts (`"free"`, `"clean"`, `"typeset"`,
    /// `"sfxAndTones"`, `"printPrep"`) stored inside Workspace JSON / `panelLayout`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_layouts: BTreeMap<String, serde_json::Value>,
    /// The user's layout saved on the first preset entry; skipped in the preference JSON.
    #[serde(skip)]
    pub saved_before_room: Option<MangaRoomLayout>,
}

impl MangaRoomState {
    /// Switches to `room` and returns the layout the host should apply.
    ///
    /// Entering a preset from `Free` (or without a snapshot) saves `current`; later preset
    /// switches never overwrite it. `Free` restores and clears the snapshot.
    pub fn switch(&mut self, room: MangaRoom, current: &MangaRoomLayout) -> MangaRoomLayout {
        if room == MangaRoom::Free {
            self.active = MangaRoom::Free;
            return self.saved_before_room.take().unwrap_or_else(|| current.clone());
        }
        let base = match self.saved_before_room.clone() {
            Some(saved) => saved,
            None => {
                let saved = current.clone();
                self.saved_before_room = Some(saved.clone());
                saved
            }
        };
        self.active = room;
        MangaRoomLayout::for_room(room, &base)
    }

    /// Whether a preset room currently owns the layout.
    pub fn preset_active(&self) -> bool {
        self.active.is_preset()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_layout() -> MangaRoomLayout {
        MangaRoomLayout {
            panels: MangaRoomPanels {
                layers: true,
                color: true,
                properties: true,
                character: true,
                navigator: true,
                history: true,
                manga: true,
                brushes: true,
            },
            manga_tab: Some("balloon".to_owned()),
        }
    }

    #[test]
    fn serde_round_trip_and_empty_default() {
        let mut state = MangaRoomState::default();
        state.active = MangaRoom::SfxAndTones;
        state.saved_before_room = Some(user_layout());
        let json = serde_json::to_string(&state).unwrap();
        // The snapshot is not persisted; `active` is.
        assert!(json.contains("\"active\":\"sfxAndTones\""), "{json}");
        let back: MangaRoomState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.active, MangaRoom::SfxAndTones);
        assert!(back.saved_before_room.is_none());

        let empty: MangaRoomState = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, MangaRoomState::default());
        assert_eq!(empty.active, MangaRoom::Free);
        assert!(!empty.preset_active());

        // Per-room custom workspace snapshots round-trip when present and default empty for old JSON.
        let mut custom = MangaRoomState::default();
        custom.active = MangaRoom::Typeset;
        custom.custom_layouts.insert("typeset".into(), serde_json::json!({ "left": ["pages", "typesetter"] }));
        let custom_json = serde_json::to_string(&custom).unwrap();
        assert!(custom_json.contains("\"customLayouts\""));
        let custom_back: MangaRoomState = serde_json::from_str(&custom_json).unwrap();
        assert_eq!(custom_back, custom);
    }

    #[test]
    fn presets_keep_the_first_user_layout_and_free_restores_it() {
        let user = user_layout();
        let mut state = MangaRoomState::default();
        let mut current = user.clone();

        for room in [MangaRoom::Clean, MangaRoom::Typeset, MangaRoom::SfxAndTones, MangaRoom::PrintPrep] {
            let applied = state.switch(room, &current);
            assert_eq!(state.active, room);
            // The snapshot stays the user's own layout, never another room's.
            assert_eq!(state.saved_before_room.as_ref(), Some(&user), "{room:?} overwrote the snapshot");
            // The invariant for every room.
            assert!(applied.panels.layers, "{room:?} hid Layers");
            current = applied;
        }

        let restored = state.switch(MangaRoom::Free, &current);
        assert_eq!(restored, user);
        assert_eq!(state.active, MangaRoom::Free);
        assert!(state.saved_before_room.is_none(), "Free must clear the snapshot");
    }

    #[test]
    fn room_specific_panels_and_tabs() {
        let user = user_layout();

        let clean = MangaRoomLayout::for_room(MangaRoom::Clean, &user);
        assert!(clean.panels.layers);
        assert!(!clean.panels.color && !clean.panels.properties && !clean.panels.character);
        assert!(!clean.panels.navigator && !clean.panels.history && !clean.panels.manga);
        assert!(!clean.panels.brushes);
        assert_eq!(clean.manga_tab, None);

        let typeset = MangaRoomLayout::for_room(MangaRoom::Typeset, &user);
        assert!(typeset.panels.layers && typeset.panels.manga);
        assert_eq!(typeset.manga_tab.as_deref(), Some("typesetter"));

        let sfx = MangaRoomLayout::for_room(MangaRoom::SfxAndTones, &user);
        assert!(sfx.panels.layers && sfx.panels.manga);
        assert_eq!(sfx.manga_tab.as_deref(), Some("sfx"));
        assert!(!sfx.panels.color && !sfx.panels.properties && !sfx.panels.navigator && !sfx.panels.history);

        let prep = MangaRoomLayout::for_room(MangaRoom::PrintPrep, &user);
        assert!(prep.panels.layers && prep.panels.manga);
        assert_eq!(prep.manga_tab.as_deref(), Some("pages"));
    }

    #[test]
    fn presets_never_leave_layers_hidden() {
        let mut base = user_layout();
        base.panels.layers = false;
        for room in MangaRoom::ALL {
            assert!(MangaRoomLayout::for_room(room, &base).panels.layers, "{room:?} kept Layers hidden");
        }
    }
}
