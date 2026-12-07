//! Manga Rooms: the built-in `Free` and `Clean` workspace modes plus the layouts the merge of
//! Rooms and Workspaces seeds once.
//!
//! Workspaces are now the single source of truth (`app.ui.workspace` + `Preferences::workspaces`).
//! `Free` is the user's own layout (and the snapshot taken before entering a preset), `Clean` hides
//! every dock group but `Layers`, and `Typeset` / `Sfx` / `Prep` are ordinary saved workspaces
//! seeded on first launch with a `mangaPreset` marker. The module keeps the pure layout rules the
//! desktop seam applies; it stores no parallel room registry.

use serde::{Deserialize, Serialize};

/// Virtual workspace key for the user's own layout (no preset).
pub const FREE_WORKSPACE: &str = "Free";
/// Virtual workspace key for the cleaned-up interface (Layers and the canvas only).
pub const CLEAN_WORKSPACE: &str = "Clean";
/// Old `panelLayout` key the rooms UI wrote (`mangaRooms` bodies are read too); kept only so a
/// preference file saved before workspaces were unified still migrates.
pub const ROOM_KEY: &str = "mangaRoom";

/// A simplified manga workflow preset. `Free` and `Clean` are virtual; the other three seed saved
/// workspaces once (`mangaPreset` marker) and keep working after the user edits or deletes them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MangaRoom {
    #[default]
    Free,
    Clean,
    Typeset,
    SfxAndTones,
    PrintPrep,
}

impl MangaRoom {
    /// Every preset in chip order.
    pub const ALL: [MangaRoom; 5] = [MangaRoom::Free, MangaRoom::Clean, MangaRoom::Typeset, MangaRoom::SfxAndTones, MangaRoom::PrintPrep];

    /// Whether this room is one of the three seeded layout presets.
    pub fn is_seeded(self) -> bool {
        matches!(self, MangaRoom::Typeset | MangaRoom::SfxAndTones | MangaRoom::PrintPrep)
    }

    /// Stable preference key (also the serde name and the `mangaPreset` marker).
    pub fn key(self) -> &'static str {
        match self {
            MangaRoom::Free => "free",
            MangaRoom::Clean => "clean",
            MangaRoom::Typeset => "typeset",
            MangaRoom::SfxAndTones => "sfxAndTones",
            MangaRoom::PrintPrep => "printPrep",
        }
    }

    /// The room a saved workspace's `mangaPreset` marker names.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|room| room.key() == key)
    }
}

/// Saved workspaces seeded once (`manga_workspaces_seeded`) for the three full layout stages.
pub const SEEDED_WORKSPACES: [(&str, MangaRoom); 3] =
    [("Typeset", MangaRoom::Typeset), ("Sfx", MangaRoom::SfxAndTones), ("Prep", MangaRoom::PrintPrep)];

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
    /// Panel id active in the Manga group (`typesetter`, `sfx`, `pages`, …).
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
    fn room_keys_round_trip_and_markers_map_back() {
        for room in MangaRoom::ALL {
            assert_eq!(MangaRoom::from_key(room.key()), Some(room), "{room:?}");
        }
        assert_eq!(MangaRoom::from_key("nope"), None);
        assert!(MangaRoom::Typeset.is_seeded() && !MangaRoom::Clean.is_seeded());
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
