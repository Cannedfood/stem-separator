//! The pieces of a drum kit and the MIDI notes they are written as.
//!
//! Drum hits are stored as notes whose pitch is the MIDI note of their piece, so a MIDI file
//! of them plays on a drum machine without the app. Which note stands for which piece is
//! not the same everywhere: [`NoteMap`] holds the common maps, and the settings name the
//! one new kits start from. A song's own [`KitPiece`] list (in `notes.json`, next to the
//! hits) says which pieces its drums have, in which order they are shown, and the note of
//! each, which can be any.

use serde::{Deserialize, Serialize};

use crate::store::Note;

/// A piece of the kit as a map knows it. `kind` names the piece the same way in every map.
/// (Where the maps here share a kind, they also share its note: Roland's follows General
/// MIDI wherever General MIDI has the piece.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub kind: &'static str,
    pub name: &'static str,
    pub note: u8,
}

const fn piece(kind: &'static str, name: &'static str, note: u8) -> Piece {
    Piece { kind, name, note }
}

/// The General MIDI percussion map (Level 1, notes 35 to 81). The kinds a drum kit has
/// come first, then the rest of the percussion.
const GENERAL_MIDI: &[Piece] = &[
    piece("kick", "Kick", 36),
    piece("kick_2", "Kick 2", 35),
    piece("snare", "Snare", 38),
    piece("snare_rim", "Snare rim shot", 40),
    piece("side_stick", "Side stick", 37),
    piece("hat_closed", "Closed hi-hat", 42),
    piece("hat_open", "Open hi-hat", 46),
    piece("hat_pedal", "Hi-hat pedal", 44),
    piece("tom_1", "Tom 1 (high)", 48),
    piece("tom_2", "Tom 2 (low)", 45),
    piece("tom_3", "Tom 3 (floor)", 43),
    piece("tom_high", "High tom", 50),
    piece("tom_low_mid", "Low-mid tom", 47),
    piece("tom_low_floor", "Low floor tom", 41),
    piece("crash", "Crash", 49),
    piece("crash_2", "Crash 2", 57),
    piece("ride", "Ride", 51),
    piece("ride_bell", "Ride bell", 53),
    piece("ride_2", "Ride 2", 59),
    piece("china", "China", 52),
    piece("splash", "Splash", 55),
    piece("clap", "Hand clap", 39),
    piece("tambourine", "Tambourine", 54),
    piece("cowbell", "Cowbell", 56),
    piece("vibraslap", "Vibraslap", 58),
    piece("bongo_high", "High bongo", 60),
    piece("bongo_low", "Low bongo", 61),
    piece("conga_high_mute", "Muted high conga", 62),
    piece("conga_high", "Open high conga", 63),
    piece("conga_low", "Low conga", 64),
    piece("timbale_high", "High timbale", 65),
    piece("timbale_low", "Low timbale", 66),
    piece("agogo_high", "High agogo", 67),
    piece("agogo_low", "Low agogo", 68),
    piece("cabasa", "Cabasa", 69),
    piece("maracas", "Maracas", 70),
    piece("whistle_short", "Short whistle", 71),
    piece("whistle_long", "Long whistle", 72),
    piece("guiro_short", "Short guiro", 73),
    piece("guiro_long", "Long guiro", 74),
    piece("claves", "Claves", 75),
    piece("woodblock_high", "High wood block", 76),
    piece("woodblock_low", "Low wood block", 77),
    piece("cuica_mute", "Muted cuica", 78),
    piece("cuica_open", "Open cuica", 79),
    piece("triangle_mute", "Muted triangle", 80),
    piece("triangle_open", "Open triangle", 81),
];

/// The default map of Roland's V-Drums, as Roland gives it for the TD-27: a head and a rim
/// (or a bow and an edge) per pad, mostly on the General MIDI notes.
const ROLAND_V_DRUMS: &[Piece] = &[
    piece("kick", "Kick", 36),
    piece("snare", "Snare", 38),
    piece("snare_rim", "Snare rim shot", 40),
    piece("side_stick", "Side stick", 37),
    piece("hat_closed", "Closed hi-hat", 42),
    piece("hat_closed_edge", "Closed hi-hat edge", 22),
    piece("hat_open", "Open hi-hat", 46),
    piece("hat_open_edge", "Open hi-hat edge", 26),
    piece("hat_pedal", "Hi-hat pedal", 44),
    piece("tom_1", "Tom 1 (high)", 48),
    piece("tom_1_rim", "Tom 1 rim", 50),
    piece("tom_2", "Tom 2 (low)", 45),
    piece("tom_2_rim", "Tom 2 rim", 47),
    piece("tom_3", "Tom 3 (floor)", 43),
    piece("tom_3_rim", "Tom 3 rim", 58),
    piece("crash", "Crash", 49),
    piece("crash_edge", "Crash edge", 55),
    piece("crash_2", "Crash 2", 57),
    piece("crash_2_edge", "Crash 2 edge", 52),
    piece("ride", "Ride", 51),
    piece("ride_edge", "Ride edge", 59),
    piece("ride_bell", "Ride bell", 53),
    piece("aux_1", "Aux 1", 27),
    piece("aux_1_rim", "Aux 1 rim", 28),
    piece("aux_2", "Aux 2", 29),
    piece("aux_2_rim", "Aux 2 rim", 30),
    piece("aux_3", "Aux 3", 31),
    piece("aux_3_rim", "Aux 3 rim", 32),
];

/// A kit for a song that has none yet, from the top row to the bottom one: the cymbals
/// above, the kick at the bottom, as drum notation and most drum editors have them.
const DEFAULT_KIT: &[&str] = &[
    "crash",
    "ride",
    "hat_open",
    "hat_closed",
    "tom_1",
    "tom_2",
    "tom_3",
    "snare",
    "kick",
];

/// Which note stands for which piece of the kit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoteMap {
    #[default]
    GeneralMidi,
    RolandVDrums,
}

impl NoteMap {
    pub const ALL: [Self; 2] = [Self::GeneralMidi, Self::RolandVDrums];

    /// As the settings file has it.
    pub fn key(self) -> &'static str {
        match self {
            Self::GeneralMidi => "general-midi",
            Self::RolandVDrums => "roland-v-drums",
        }
    }

    /// From the settings file; General MIDI for anything unknown.
    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|m| m.key() == key)
            .unwrap_or_default()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::GeneralMidi => "General MIDI",
            Self::RolandVDrums => "Roland V-Drums",
        }
    }

    /// Every piece the map has a note for.
    pub fn pieces(self) -> &'static [Piece] {
        match self {
            Self::GeneralMidi => GENERAL_MIDI,
            Self::RolandVDrums => ROLAND_V_DRUMS,
        }
    }

    pub fn piece(self, kind: &str) -> Option<Piece> {
        self.pieces().iter().find(|p| p.kind == kind).copied()
    }

    /// The piece played by `note`, if the map has one there.
    pub fn piece_at(self, note: u8) -> Option<Piece> {
        self.pieces().iter().find(|p| p.note == note).copied()
    }

    /// What `note` is called in this map: "Note 33" where it has nothing.
    pub fn name_of(self, note: u8) -> String {
        match self.piece_at(note) {
            Some(p) => p.name.to_string(),
            None => format!("Note {note}"),
        }
    }

    /// The kit of a song that has none yet.
    pub fn default_kit(self) -> Vec<KitPiece> {
        DEFAULT_KIT
            .iter()
            .filter_map(|kind| self.piece(kind))
            .map(KitPiece::from)
            .collect()
    }
}

/// A row of a song's drum kit: what it is called and the note its hits are written as.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KitPiece {
    pub name: String,
    pub pitch: u8,
}

impl From<Piece> for KitPiece {
    fn from(p: Piece) -> Self {
        Self {
            name: p.name.to_string(),
            pitch: p.note,
        }
    }
}

/// `kit` with a row added for every note of `hits` it has none for (named as `map` names
/// the note), so that no hit is without a row. Added rows go above the bottom row (the
/// kick, usually), the higher notes above the lower ones.
pub fn complete_kit(mut kit: Vec<KitPiece>, hits: &[Note], map: NoteMap) -> Vec<KitPiece> {
    let mut missing: Vec<u8> = hits
        .iter()
        .map(|n| n.pitch)
        .filter(|p| !kit.iter().any(|k| k.pitch == *p))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    for pitch in missing.into_iter().rev() {
        let row = match map.piece_at(pitch) {
            Some(p) => KitPiece::from(p),
            None => KitPiece {
                name: map.name_of(pitch),
                pitch,
            },
        };
        let at = kit.len().saturating_sub(1);
        kit.insert(at, row);
    }
    kit
}

/// The lowest note no row of `kit` has, counted from 35 (where General MIDI's percussion
/// starts), for a piece made up by hand.
pub fn free_note(kit: &[KitPiece]) -> Option<u8> {
    (35..=127)
        .chain(0..35)
        .find(|n| !kit.iter().any(|k| k.pitch == *n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(pitch: u8) -> Note {
        Note {
            stem: "drums".into(),
            start_s: 1.0,
            end_s: 1.1,
            pitch,
            velocity: 0.8,
        }
    }

    #[test]
    fn every_map_has_one_piece_per_note_and_per_kind() {
        // Where both maps know a piece, it is on the same note.
        for a in NoteMap::GeneralMidi.pieces() {
            if let Some(b) = NoteMap::RolandVDrums.piece(a.kind) {
                assert_eq!(a.note, b.note, "{}", a.name);
            }
        }
        for map in NoteMap::ALL {
            let pieces = map.pieces();
            for (i, a) in pieces.iter().enumerate() {
                for b in &pieces[i + 1..] {
                    assert_ne!(a.note, b.note, "{} {}", map.name(), a.name);
                    assert_ne!(a.kind, b.kind, "{} {}", map.name(), a.name);
                }
            }
            assert_eq!(map.default_kit().len(), DEFAULT_KIT.len(), "{}", map.name());
            assert_eq!(NoteMap::from_key(map.key()), map);
        }
        assert_eq!(NoteMap::from_key("nonsense"), NoteMap::GeneralMidi);
    }

    #[test]
    fn hits_without_a_row_get_one_above_the_kick() {
        let kit = vec![
            KitPiece::from(GENERAL_MIDI[2]), // snare
            KitPiece::from(GENERAL_MIDI[0]), // kick
        ];
        let kit = complete_kit(
            kit,
            &[hit(36), hit(56), hit(33), hit(56)],
            NoteMap::GeneralMidi,
        );
        let rows: Vec<(&str, u8)> = kit.iter().map(|k| (k.name.as_str(), k.pitch)).collect();
        assert_eq!(
            rows,
            [
                ("Snare", 38),
                ("Cowbell", 56),
                ("Note 33", 33),
                ("Kick", 36)
            ]
        );
    }

    #[test]
    fn a_free_note_starts_at_the_percussion() {
        let kit = NoteMap::GeneralMidi.default_kit();
        let free = free_note(&kit).unwrap();
        assert_eq!(free, 35);
        assert!(!kit.iter().any(|k| k.pitch == free));
    }
}
