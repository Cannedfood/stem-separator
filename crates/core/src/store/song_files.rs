//! The files in a song's folder that hold what the app knows about the song, as JSON.
//!
//! ```text
//! <stems dir>/<folders as in the library folder>/<Song.mp3>.stems/
//!     song.json                 which music file this is; tempo map, sections, chords, key,
//!                               loudness, key changes, where each stem plays, check findings,
//!                               the speed and pitch the song is practised at, how the
//!                               original recording is mixed
//!     original.peaks            the waveform of the music file, as the app draws it (a cache)
//!     beats.json                the detected beats
//!     notes.json                the detected notes and drum hits of each stem
//!     lyrics.json               the transcribed words
//!     <model>/separation.json   the stems of this separation in display order, and their mix
//!     <model>/<stem>.flac …     the audio
//! ```
//!
//! A folder is a song's folder because of its `song.json`, not because of its name. Every
//! file is written whole, next to itself, and renamed into place, so a reader never sees half
//! a file. Fields this version does not know are kept when `song.json` is rewritten.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Analysis, Beat, Check, Chord, KeyChange, Note, Section, StemActivity, Word};
use crate::drum_kit::KitPiece;
use crate::tempo::{SignatureEvent, TempoEvent, TempoMap};

pub const SONG_FILE: &str = "song.json";
pub const BEATS_FILE: &str = "beats.json";
pub const NOTES_FILE: &str = "notes.json";
pub const LYRICS_FILE: &str = "lyrics.json";
pub const SEPARATION_FILE: &str = "separation.json";
pub const ORIGINAL_PEAKS_FILE: &str = "original.peaks";

/// Whether `dir` is a song folder: it has a `song.json`.
pub fn is_song_folder(dir: &Path) -> bool {
    dir.join(SONG_FILE).is_file()
}

/// Whether `path` is a song folder or something in one.
pub fn is_in_song_folder(path: &Path) -> bool {
    path.ancestors().any(is_song_folder)
}

/// Version of the layout of these files; written into each of them.
pub const FORMAT: u32 = 1;

fn format() -> u32 {
    FORMAT
}

/// The music file a song folder belongs to. `path` is what ties the folder to a song of the
/// library; the tags are there for a person reading the file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_s: f64,
    /// Size in bytes and SHA-256 of the music file, taken when the folder was made (or by
    /// the first library scan after that, for a folder from before these fields). By them
    /// the song is found again after its music file was moved or renamed; a file whose
    /// content changed (new tags) is no longer recognised. 0 and empty: not taken yet.
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TempoFile {
    /// Where bar 1 starts in the audio.
    pub first_downbeat_s: f64,
    pub tempos: Vec<TempoEvent>,
    pub signatures: Vec<SignatureEvent>,
}

impl TempoFile {
    pub fn of(map: &TempoMap) -> Self {
        Self {
            first_downbeat_s: map.first_downbeat_s(),
            tempos: map.tempos().to_vec(),
            signatures: map.signatures().to_vec(),
        }
    }

    pub fn map(&self) -> TempoMap {
        TempoMap::from_events(
            self.first_downbeat_s,
            self.tempos.clone(),
            self.signatures.clone(),
        )
    }
}

/// How the song is played for practising. Absent from the file while it is played as
/// recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Practice {
    /// Playback speed in percent of the recorded one.
    pub speed_percent: i32,
    /// By how many semitones the song is played higher (or, negative, lower).
    pub pitch_semitones: i32,
}

impl Default for Practice {
    fn default() -> Self {
        Self {
            speed_percent: 100,
            pitch_semitones: 0,
        }
    }
}

impl Practice {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How the original recording (the music file itself) sounds next to the stems made from
/// it. Absent from the file while it is as the app sets it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginalMix {
    pub gain_db: f64,
    /// Whether the user muted it or took the mute away, against the rule below. Absent:
    /// the rule decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
}

impl OriginalMix {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the original is muted. Left alone it is muted where stems are shown, which
    /// would sound on top of it, and heard where there are none.
    pub fn is_muted(&self, has_stems: bool) -> bool {
        self.muted.unwrap_or(has_stems)
    }

    /// The user muted the original or took the mute away. Only a choice against the rule
    /// is kept: one that agrees with it follows the rule again when stems come or go.
    pub fn set_muted(&mut self, muted: bool, has_stems: bool) {
        self.muted = (muted != has_stems).then_some(muted);
    }
}

/// `song.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SongFile {
    pub format: u32,
    pub source: Source,
    /// Absent until a tempo map was saved, by the user or by the analysis.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tempo: Option<TempoFile>,
    pub sections: Vec<Section>,
    pub chords: Vec<Chord>,
    /// Absent until a step of the analysis stored something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis: Option<Analysis>,
    pub key_changes: Vec<KeyChange>,
    pub stem_activity: Vec<StemActivity>,
    pub checks: Vec<Check>,
    #[serde(skip_serializing_if = "Practice::is_default")]
    pub practice: Practice,
    #[serde(skip_serializing_if = "OriginalMix::is_default")]
    pub original: OriginalMix,
    /// What another program, or a later version of this one, put into the file.
    #[serde(flatten)]
    pub other: serde_json::Map<String, Value>,
}

impl Default for SongFile {
    fn default() -> Self {
        Self {
            format: FORMAT,
            source: Source::default(),
            tempo: None,
            sections: Vec::new(),
            chords: Vec::new(),
            analysis: None,
            key_changes: Vec::new(),
            stem_activity: Vec::new(),
            checks: Vec::new(),
            practice: Practice::default(),
            original: OriginalMix::default(),
            other: serde_json::Map::new(),
        }
    }
}

impl SongFile {
    /// An id no section or chord of the song has.
    pub fn next_id(&self) -> i64 {
        let sections = self.sections.iter().map(|s| s.id);
        let chords = self.chords.iter().map(|c| c.id);
        sections.chain(chords).max().unwrap_or(0) + 1
    }
}

/// `beats.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BeatsFile {
    #[serde(default = "format")]
    pub format: u32,
    pub beats: Vec<Beat>,
}

/// `notes.json`: the notes of each stem, by stem name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotesFile {
    #[serde(default = "format")]
    pub format: u32,
    pub stems: BTreeMap<String, Vec<Note>>,
    /// The pieces of the drum kit of a stem, top row first, with the note of each: the
    /// stems whose hits are drawn by hand. A stem without one has the kit of the note map
    /// in the settings.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub kits: BTreeMap<String, Vec<KitPiece>>,
}

/// `lyrics.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsFile {
    #[serde(default = "format")]
    pub format: u32,
    /// Whisper language code.
    pub language: String,
    /// The model that transcribed them.
    pub model: String,
    pub words: Vec<Word>,
}

/// One stem of a separation: its audio file (in the same folder) and how it is mixed and
/// shown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StemFile {
    pub name: String,
    pub file: String,
    pub gain_db: f64,
    pub muted: bool,
    pub soloed: bool,
    /// `wave` or `notes`.
    pub view: String,
    pub show_lyrics: bool,
}

impl Default for StemFile {
    fn default() -> Self {
        Self {
            name: String::new(),
            file: String::new(),
            gain_db: 0.0,
            muted: false,
            soloed: false,
            view: "wave".into(),
            show_lyrics: true,
        }
    }
}

/// `<model>/separation.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeparationFile {
    #[serde(default = "format")]
    pub format: u32,
    pub model: String,
    /// When the stems were made, in milliseconds since 1970; the latest one is the
    /// separation a song opens with.
    pub separated_at_unix_ms: u64,
    /// In display order.
    pub stems: Vec<StemFile>,
}

/// Reads a JSON file; `None` if there is no such file.
pub fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // The folder is gone, or the path runs through a file: not there either.
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .with_context(|| format!("{} is not valid", path.display()))
}

/// Writes a JSON file so that it is either the old or the new one, never part of one. The
/// folder has to exist: a folder that was deleted is not brought back by a write.
pub fn write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = to_text(&serde_json::to_value(value)?);
    let tmp = path.with_extension("json.tmp");
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        std::fs::remove_file(&tmp).ok();
    }
    result.with_context(|| format!("writing {}", path.display()))
}

/// JSON for people: the structure is indented, and each entry of a list of plain records
/// (a chord, a note, a beat) is one line.
pub fn to_text(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out.push('\n');
    out
}

fn is_nested(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.values().any(|v| v.is_object() || v.is_array()),
        Value::Array(a) => a.iter().any(|v| v.is_object() || v.is_array()),
        _ => false,
    }
}

fn write_value(out: &mut String, v: &Value, indent: usize) {
    let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n(' ', n));
    match v {
        Value::Object(m) if is_nested(v) => {
            out.push_str("{\n");
            for (i, (key, value)) in m.iter().enumerate() {
                pad(out, indent + 2);
                out.push_str(&Value::String(key.clone()).to_string());
                out.push_str(": ");
                write_value(out, value, indent + 2);
                out.push_str(if i + 1 < m.len() { ",\n" } else { "\n" });
            }
            pad(out, indent);
            out.push('}');
        }
        Value::Array(a) if is_nested(v) => {
            out.push_str("[\n");
            for (i, value) in a.iter().enumerate() {
                pad(out, indent + 2);
                write_value(out, value, indent + 2);
                out.push_str(if i + 1 < a.len() { ",\n" } else { "\n" });
            }
            pad(out, indent);
            out.push(']');
        }
        flat => out.push_str(&flat.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_readable_and_reads_back() {
        let song = SongFile {
            source: Source {
                path: "/music/a \"quoted\".mp3".into(),
                title: "Ünï".into(),
                ..Default::default()
            },
            chords: vec![
                Chord {
                    id: 1,
                    start_s: 0.1,
                    end_s: 2.0,
                    label: "Am".into(),
                },
                Chord {
                    id: 2,
                    start_s: 2.0,
                    end_s: 4.0,
                    label: "F#".into(),
                },
            ],
            ..Default::default()
        };
        let text = to_text(&serde_json::to_value(&song).unwrap());
        // One chord per line, and the fields in the order they are declared.
        assert!(
            text.contains("\n    {\"id\":1,\"start_s\":0.1,\"end_s\":2.0,\"label\":\"Am\"},\n"),
            "{text}"
        );
        assert!(text.starts_with("{\n  \"format\": 1,\n  \"source\": {\"path\":"));
        assert_eq!(serde_json::from_str::<SongFile>(&text).unwrap(), song);
    }

    #[test]
    fn unknown_fields_survive_and_missing_ones_have_defaults() {
        let text = r#"{"source": {"path": "/m/a.mp3"}, "rating": 5, "tags": ["live"]}"#;
        let song: SongFile = serde_json::from_str(text).unwrap();
        assert_eq!(song.source.path, "/m/a.mp3");
        assert!(song.tempo.is_none() && song.analysis.is_none() && song.chords.is_empty());
        let again: Value = serde_json::to_value(&song).unwrap();
        assert_eq!(again["rating"], 5);
        assert_eq!(again["tags"][0], "live");

        let stem: StemFile =
            serde_json::from_str(r#"{"name": "bass", "file": "bass.flac"}"#).unwrap();
        assert_eq!((stem.view.as_str(), stem.show_lyrics), ("wave", true));
    }

    #[test]
    fn a_file_is_replaced_whole_and_a_missing_one_is_none() {
        let dir = std::env::temp_dir().join(format!("stem-songfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(BEATS_FILE);
        assert!(read::<BeatsFile>(&path).unwrap().is_none());
        let beats = BeatsFile {
            format: FORMAT,
            beats: vec![Beat {
                time_s: 0.5,
                downbeat: true,
            }],
        };
        write(&path, &beats).unwrap();
        write(&path, &beats).unwrap();
        assert_eq!(read::<BeatsFile>(&path).unwrap().unwrap(), beats);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1); // no temp file left
        std::fs::write(&path, "{ not json").unwrap();
        assert!(read::<BeatsFile>(&path).is_err());
        // Nothing is written into a folder that is gone.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(write(&path, &beats).is_err());
        assert!(read::<BeatsFile>(&path).unwrap().is_none());
        assert!(!dir.exists());
    }
}
