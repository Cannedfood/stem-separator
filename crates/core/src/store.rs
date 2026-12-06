//! SQLite-backed library.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

use crate::tempo::{SignatureEvent, TempoEvent, TempoMap};

mod analysis_steps;

const MIGRATIONS: &[&str] = &[
    // 1
    "
    CREATE TABLE tracks (
        id INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE,
        file_size INTEGER NOT NULL DEFAULT 0,
        mtime INTEGER NOT NULL DEFAULT 0,
        content_hash TEXT,
        title TEXT NOT NULL DEFAULT '',
        artist TEXT NOT NULL DEFAULT '',
        album TEXT NOT NULL DEFAULT '',
        duration_s REAL NOT NULL DEFAULT 0,
        sample_rate INTEGER NOT NULL DEFAULT 0,
        channels INTEGER NOT NULL DEFAULT 0,
        added_at INTEGER NOT NULL DEFAULT (unixepoch()),
        missing INTEGER NOT NULL DEFAULT 0
    );
    CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album, tokenize = 'unicode61 remove_diacritics 2');

    CREATE TABLE separations (
        id INTEGER PRIMARY KEY,
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        model TEXT NOT NULL,
        status TEXT NOT NULL,
        error TEXT,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        finished_at INTEGER
    );
    CREATE INDEX separations_track ON separations(track_id);

    CREATE TABLE stems (
        id INTEGER PRIMARY KEY,
        separation_id INTEGER NOT NULL REFERENCES separations(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        path TEXT NOT NULL,
        sort_order INTEGER NOT NULL,
        gain_db REAL NOT NULL DEFAULT 0,
        muted INTEGER NOT NULL DEFAULT 0,
        soloed INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX stems_separation ON stems(separation_id);

    CREATE TABLE tempo_events (
        id INTEGER PRIMARY KEY,
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        bar INTEGER NOT NULL,
        bpm REAL NOT NULL
    );
    CREATE TABLE signature_events (
        id INTEGER PRIMARY KEY,
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        bar INTEGER NOT NULL,
        numerator INTEGER NOT NULL,
        denominator INTEGER NOT NULL
    );
    CREATE TABLE grid_anchor (
        track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
        first_downbeat_s REAL NOT NULL
    );

    CREATE TABLE sections (
        id INTEGER PRIMARY KEY,
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        start_s REAL NOT NULL,
        end_s REAL NOT NULL,
        color INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX sections_track ON sections(track_id);
    ",
    // 2: results of the automatic analysis. (`sections.auto` once told detected sections
    // from the user's; it is no longer read or written.)
    "
    ALTER TABLE sections ADD COLUMN auto INTEGER NOT NULL DEFAULT 0;

    CREATE TABLE analysis (
        track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
        analyzed_at INTEGER NOT NULL DEFAULT (unixepoch()),
        key TEXT NOT NULL DEFAULT '',
        key_confidence REAL NOT NULL DEFAULT 0,
        tuning_cents REAL NOT NULL DEFAULT 0,
        loudness_lufs REAL,
        peak_db REAL NOT NULL DEFAULT 0,
        bpm REAL
    );
    CREATE TABLE beats (
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        time_s REAL NOT NULL,
        downbeat INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX beats_track ON beats(track_id, time_s);
    CREATE TABLE chords (
        id INTEGER PRIMARY KEY,
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        start_s REAL NOT NULL,
        end_s REAL NOT NULL,
        label TEXT NOT NULL
    );
    CREATE INDEX chords_track ON chords(track_id, start_s);
    CREATE TABLE stem_activity (
        id INTEGER PRIMARY KEY,
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        stem TEXT NOT NULL,
        start_s REAL NOT NULL,
        end_s REAL NOT NULL
    );
    CREATE INDEX stem_activity_track ON stem_activity(track_id);
    ",
    // 3: notes, key changes, lyrics, quality checks; how each stem is shown
    "
    ALTER TABLE stems ADD COLUMN view TEXT NOT NULL DEFAULT 'wave';
    ALTER TABLE stems ADD COLUMN show_lyrics INTEGER NOT NULL DEFAULT 1;

    CREATE TABLE notes (
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        stem TEXT NOT NULL,
        start_s REAL NOT NULL,
        end_s REAL NOT NULL,
        pitch INTEGER NOT NULL,
        velocity REAL NOT NULL DEFAULT 0.8
    );
    CREATE INDEX notes_track ON notes(track_id, stem, start_s);
    CREATE TABLE key_changes (
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        start_s REAL NOT NULL,
        key TEXT NOT NULL
    );
    CREATE INDEX key_changes_track ON key_changes(track_id, start_s);
    CREATE TABLE checks (
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        stem TEXT NOT NULL DEFAULT '',
        kind TEXT NOT NULL,
        message TEXT NOT NULL
    );
    CREATE INDEX checks_track ON checks(track_id);
    CREATE TABLE lyrics (
        track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
        start_s REAL NOT NULL,
        end_s REAL NOT NULL,
        text TEXT NOT NULL,
        line_start INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX lyrics_track ON lyrics(track_id, start_s);
    CREATE TABLE lyrics_info (
        track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
        language TEXT NOT NULL DEFAULT '',
        model TEXT NOT NULL DEFAULT ''
    );
    ",
];

#[derive(Clone, Debug, Default)]
pub struct NewTrack {
    pub path: PathBuf,
    pub file_size: u64,
    pub mtime: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_s: f64,
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_s: f64,
    pub missing: bool,
    /// True if a finished separation exists.
    pub separated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stem {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    pub gain_db: f64,
    pub muted: bool,
    pub soloed: bool,
    /// What the track shows: `wave` or `notes`.
    pub view: String,
    /// Vocals only: whether the lyrics are shown next to the track.
    pub show_lyrics: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Separation {
    pub id: i64,
    pub track_id: i64,
    pub model: String,
    pub stems: Vec<Stem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub id: i64,
    pub track_id: i64,
    pub name: String,
    pub start_s: f64,
    pub end_s: f64,
    /// Index into the UI's section palette.
    pub color: u32,
}

/// Song-level results of the automatic analysis.
#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    /// E.g. "A minor"; empty if no key was found.
    pub key: String,
    /// How clearly the key stood out from the runner-up (about 0 to 0.5).
    pub key_confidence: f64,
    /// Deviation from A = 440 Hz in cents.
    pub tuning_cents: f64,
    /// Integrated loudness (EBU R 128); `None` for silence.
    pub loudness_lufs: Option<f64>,
    /// Sample peak in dBFS.
    pub peak_db: f64,
    /// Main tempo; `None` if no beats were detected.
    pub bpm: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chord {
    /// Row id; ignored when the chords of an analysis run are stored.
    pub id: i64,
    pub start_s: f64,
    pub end_s: f64,
    /// Free text, such as `Am` or `F#`; [`NO_CHORD`] where the user says there is none.
    pub label: String,
}

/// Label of a chord the user put where nothing should be detected.
pub const NO_CHORD: &str = "N.C.";

/// A stretch of time in which a stem plays.
#[derive(Clone, Debug, PartialEq)]
pub struct StemActivity {
    pub stem: String,
    pub start_s: f64,
    pub end_s: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Beat {
    pub time_s: f64,
    pub downbeat: bool,
}

/// A detected note of one stem. For the drums, `pitch` is the General MIDI drum number
/// ([`DRUM_KICK`], [`DRUM_SNARE`], [`DRUM_HAT`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub stem: String,
    pub start_s: f64,
    pub end_s: f64,
    /// MIDI note number; 60 is middle C.
    pub pitch: u8,
    /// Loudness from 0 to 1.
    pub velocity: f64,
}

pub const DRUM_KICK: u8 = 36;
pub const DRUM_SNARE: u8 = 38;
pub const DRUM_HAT: u8 = 42;

/// From `start_s` on (until the next change) the song is in `key`.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyChange {
    pub start_s: f64,
    pub key: String,
}

/// Something a quality check found. `stem` is empty for a finding about the whole song.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub stem: String,
    /// `clipping`, `silent` or `bleed`.
    pub kind: String,
    pub message: String,
}

/// One sung word.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub start_s: f64,
    pub end_s: f64,
    pub text: String,
    /// True for the first word of a line.
    pub line_start: bool,
}

/// A detected section: `(name, start_s, end_s, color)`.
pub type AutoSection = (String, f64, f64, u32);

pub struct Store {
    conn: Mutex<Connection>,
}

const TRACK_COLUMNS: &str = "t.id, t.path, t.title, t.artist, t.album, t.duration_s, t.missing,
    EXISTS (SELECT 1 FROM separations s WHERE s.track_id = t.id AND s.status = 'done')";

fn track_from_row(row: &rusqlite::Row) -> rusqlite::Result<Track> {
    Ok(Track {
        id: row.get(0)?,
        path: PathBuf::from(row.get::<_, String>(1)?),
        title: row.get(2)?,
        artist: row.get(3)?,
        album: row.get(4)?,
        duration_s: row.get(5)?,
        missing: row.get(6)?,
        separated: row.get(7)?,
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "foreign_keys", true)?;
        let version = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    // ---- tracks -------------------------------------------------------------------------

    /// Inserts a track or refreshes its metadata (matched by path). Returns the track id.
    pub fn upsert_track(&self, t: &NewTrack) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let path = t.path.to_string_lossy();
        let id: i64 = tx.query_row(
            "INSERT INTO tracks (path, file_size, mtime, title, artist, album, duration_s, sample_rate, channels)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(path) DO UPDATE SET file_size = ?2, mtime = ?3, title = ?4, artist = ?5, album = ?6,
                 duration_s = ?7, sample_rate = ?8, channels = ?9, missing = 0
             RETURNING id",
            params![path, t.file_size as i64, t.mtime, t.title, t.artist, t.album, t.duration_s, t.sample_rate, t.channels],
            |r| r.get(0),
        )?;
        tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", [id])?;
        tx.execute(
            "INSERT INTO tracks_fts (rowid, title, artist, album) VALUES (?1, ?2, ?3, ?4)",
            params![id, t.title, t.artist, t.album],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// `(file_size, mtime)` of a known, non-missing track; used to skip unchanged files when scanning.
    pub fn track_fingerprint(&self, path: &Path) -> Result<Option<(u64, i64)>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT file_size, mtime FROM tracks WHERE path = ?1 AND missing = 0",
                [path.to_string_lossy()],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn track(&self, id: i64) -> Result<Option<Track>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                &format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.id = ?1"),
                [id],
                track_from_row,
            )
            .optional()?)
    }

    pub fn track_count(&self) -> Result<u64> {
        Ok(self
            .conn
            .lock()
            .query_row("SELECT count(*) FROM tracks WHERE missing = 0", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }

    /// Lists tracks matching `query` (prefix match on every word over title, artist and album);
    /// an empty query lists everything.
    pub fn search_tracks(&self, query: &str) -> Result<Vec<Track>> {
        let conn = self.conn.lock();
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|w| {
                w.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
            })
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\"*"))
            .collect();
        let order =
            "ORDER BY t.artist COLLATE NOCASE, t.album COLLATE NOCASE, t.title COLLATE NOCASE";
        let rows = if terms.is_empty() {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.missing = 0 {order}"
            ))?;
            stmt.query_map([], track_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t JOIN tracks_fts f ON f.rowid = t.id
                 WHERE tracks_fts MATCH ?1 AND t.missing = 0 {order}"
            ))?;
            stmt.query_map([terms.join(" ")], track_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    /// Marks tracks below `folder` that are not in `seen` as missing. Returns how many.
    pub fn mark_missing_except(
        &self,
        folder: &Path,
        seen: &std::collections::HashSet<PathBuf>,
    ) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut count = 0;
        {
            let mut stmt = tx.prepare("SELECT id, path FROM tracks WHERE missing = 0")?;
            let rows: Vec<(i64, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, path) in rows {
                let path = PathBuf::from(path);
                if path.starts_with(folder) && !seen.contains(&path) {
                    tx.execute("UPDATE tracks SET missing = 1 WHERE id = ?1", [id])?;
                    count += 1;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }

    /// Marks tracks that are not below any of `folders` as missing (a folder was removed
    /// from the library). Returns how many.
    pub fn mark_missing_outside(&self, folders: &[PathBuf]) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut count = 0;
        {
            let mut stmt = tx.prepare("SELECT id, path FROM tracks WHERE missing = 0")?;
            let rows: Vec<(i64, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, path) in rows {
                let path = PathBuf::from(path);
                if !folders.iter().any(|f| path.starts_with(f)) {
                    tx.execute("UPDATE tracks SET missing = 1 WHERE id = ?1", [id])?;
                    count += 1;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }

    // ---- separations ----------------------------------------------------------------------

    /// Records a finished separation, replacing earlier ones of the same track and model.
    /// `stems` is `(name, path)` in display order.
    pub fn save_separation(
        &self,
        track_id: i64,
        model: &str,
        stems: &[(String, PathBuf)],
    ) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM separations WHERE track_id = ?1 AND model = ?2",
            params![track_id, model],
        )?;
        tx.execute(
            "INSERT INTO separations (track_id, model, status, finished_at) VALUES (?1, ?2, 'done', unixepoch())",
            params![track_id, model],
        )?;
        let id = tx.last_insert_rowid();
        for (i, (name, path)) in stems.iter().enumerate() {
            tx.execute(
                "INSERT INTO stems (separation_id, name, path, sort_order) VALUES (?1, ?2, ?3, ?4)",
                params![id, name, path.to_string_lossy(), i as i64],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Every stem file the library knows, as `(stem id, track id, path)`.
    pub fn stem_files(&self) -> Result<Vec<(i64, i64, PathBuf)>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT stems.id, separations.track_id, stems.path FROM stems
             JOIN separations ON separations.id = stems.separation_id ORDER BY stems.id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, PathBuf::from(r.get::<_, String>(2)?)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Points stems at where their files are now: `(stem id, path)`. All or nothing.
    pub fn set_stem_paths(&self, paths: &[(i64, PathBuf)]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for (id, path) in paths {
            tx.execute(
                "UPDATE stems SET path = ?2 WHERE id = ?1",
                params![id, path.to_string_lossy()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The most recent finished separation of a track.
    pub fn separation_for_track(&self, track_id: i64) -> Result<Option<Separation>> {
        self.separation(track_id, None)
    }

    /// Models a track has finished separations for, most recent first.
    pub fn separated_models(&self, track_id: i64) -> Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT model FROM separations WHERE track_id = ?1 AND status = 'done' ORDER BY id DESC")?;
        let rows = stmt
            .query_map([track_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(rows)
    }

    /// The finished separation of a track made with `model`, or the most recent one for `None`.
    pub fn separation(&self, track_id: i64, model: Option<&str>) -> Result<Option<Separation>> {
        let conn = self.conn.lock();
        let head: Option<(i64, String)> = conn
            .query_row(
                "SELECT id, model FROM separations
                 WHERE track_id = ?1 AND status = 'done' AND (?2 IS NULL OR model = ?2) ORDER BY id DESC LIMIT 1",
                params![track_id, model],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, model)) = head else {
            return Ok(None);
        };
        let mut stmt = conn.prepare(
            "SELECT id, name, path, gain_db, muted, soloed, view, show_lyrics FROM stems WHERE separation_id = ?1 ORDER BY sort_order",
        )?;
        let stems = stmt
            .query_map([id], |r| {
                Ok(Stem {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    path: PathBuf::from(r.get::<_, String>(2)?),
                    gain_db: r.get(3)?,
                    muted: r.get(4)?,
                    soloed: r.get(5)?,
                    view: r.get(6)?,
                    show_lyrics: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(Separation {
            id,
            track_id,
            model,
            stems,
        }))
    }

    pub fn update_stem_mix(
        &self,
        stem_id: i64,
        gain_db: f64,
        muted: bool,
        soloed: bool,
    ) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE stems SET gain_db = ?2, muted = ?3, soloed = ?4 WHERE id = ?1",
            params![stem_id, gain_db, muted, soloed],
        )?;
        Ok(())
    }

    /// Saves what a track shows (`wave` or `notes`) and whether its lyrics are visible.
    pub fn update_stem_view(&self, stem_id: i64, view: &str, show_lyrics: bool) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE stems SET view = ?2, show_lyrics = ?3 WHERE id = ?1",
            params![stem_id, view, show_lyrics],
        )?;
        Ok(())
    }

    // ---- tempo map ------------------------------------------------------------------------

    pub fn load_tempo_map(&self, track_id: i64) -> Result<TempoMap> {
        let conn = self.conn.lock();
        let anchor: f64 = conn
            .query_row(
                "SELECT first_downbeat_s FROM grid_anchor WHERE track_id = ?1",
                [track_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        let mut stmt =
            conn.prepare("SELECT bar, bpm FROM tempo_events WHERE track_id = ?1 ORDER BY bar")?;
        let tempos = stmt
            .query_map([track_id], |r| {
                Ok(TempoEvent {
                    bar: r.get(0)?,
                    bpm: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt =
            conn.prepare("SELECT bar, numerator, denominator FROM signature_events WHERE track_id = ?1 ORDER BY bar")?;
        let signatures = stmt
            .query_map([track_id], |r| {
                Ok(SignatureEvent {
                    bar: r.get(0)?,
                    numerator: r.get(1)?,
                    denominator: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(TempoMap::from_events(anchor, tempos, signatures))
    }

    pub fn save_tempo_map(&self, track_id: i64, map: &TempoMap) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM tempo_events WHERE track_id = ?1", [track_id])?;
        tx.execute(
            "DELETE FROM signature_events WHERE track_id = ?1",
            [track_id],
        )?;
        for e in map.tempos() {
            tx.execute(
                "INSERT INTO tempo_events (track_id, bar, bpm) VALUES (?1, ?2, ?3)",
                params![track_id, e.bar, e.bpm],
            )?;
        }
        for e in map.signatures() {
            tx.execute(
                "INSERT INTO signature_events (track_id, bar, numerator, denominator) VALUES (?1, ?2, ?3, ?4)",
                params![track_id, e.bar, e.numerator, e.denominator],
            )?;
        }
        tx.execute(
            "INSERT INTO grid_anchor (track_id, first_downbeat_s) VALUES (?1, ?2)
             ON CONFLICT(track_id) DO UPDATE SET first_downbeat_s = ?2",
            params![track_id, map.first_downbeat_s()],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---- sections -------------------------------------------------------------------------

    pub fn sections(&self, track_id: i64) -> Result<Vec<Section>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT id, track_id, name, start_s, end_s, color FROM sections WHERE track_id = ?1 ORDER BY start_s")?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(Section {
                    id: r.get(0)?,
                    track_id: r.get(1)?,
                    name: r.get(2)?,
                    start_s: r.get(3)?,
                    end_s: r.get(4)?,
                    color: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn insert_section(
        &self,
        track_id: i64,
        name: &str,
        start_s: f64,
        end_s: f64,
        color: u32,
    ) -> Result<Section> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO sections (track_id, name, start_s, end_s, color) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![track_id, name, start_s, end_s, color],
        )?;
        Ok(Section {
            id: conn.last_insert_rowid(),
            track_id,
            name: name.to_string(),
            start_s,
            end_s,
            color,
        })
    }

    /// Saves an edited section.
    pub fn update_section(&self, s: &Section) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE sections SET name = ?2, start_s = ?3, end_s = ?4, color = ?5 WHERE id = ?1",
            params![s.id, s.name, s.start_s, s.end_s, s.color],
        )?;
        Ok(())
    }

    pub fn delete_section(&self, id: i64) -> Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM sections WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Replaces all sections of a track with the given ones. Nothing records where a
    /// section came from: whoever calls this decides that the song's sections may go (the
    /// analysis does so for a song without sections, or when asked to overwrite them).
    pub fn replace_sections(&self, track_id: i64, sections: &[AutoSection]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM sections WHERE track_id = ?1", [track_id])?;
        for (name, start_s, end_s, color) in sections {
            tx.execute(
                "INSERT INTO sections (track_id, name, start_s, end_s, color) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![track_id, name, start_s, end_s, color],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---- analysis -------------------------------------------------------------------------

    /// True once a tempo map was saved for the track, by the user or by the analysis.
    pub fn has_tempo_map(&self, track_id: i64) -> Result<bool> {
        let conn = self.conn.lock();
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM grid_anchor WHERE track_id = ?1)",
            [track_id],
            |r| r.get(0),
        )?)
    }

    /// Stores the results of an analysis run that cannot be edited by hand, replacing those
    /// of an earlier run. Chords are stored with [`Store::save_chords`].
    pub fn save_analysis(
        &self,
        track_id: i64,
        analysis: &Analysis,
        beats: &[Beat],
        activity: &[StemActivity],
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO analysis (track_id, key, key_confidence, tuning_cents, loudness_lufs, peak_db, bpm)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                track_id,
                analysis.key,
                analysis.key_confidence,
                analysis.tuning_cents,
                analysis.loudness_lufs,
                analysis.peak_db,
                analysis.bpm
            ],
        )?;
        tx.execute("DELETE FROM beats WHERE track_id = ?1", [track_id])?;
        tx.execute("DELETE FROM stem_activity WHERE track_id = ?1", [track_id])?;
        {
            let mut stmt =
                tx.prepare("INSERT INTO beats (track_id, time_s, downbeat) VALUES (?1, ?2, ?3)")?;
            for b in beats {
                stmt.execute(params![track_id, b.time_s, b.downbeat])?;
            }
            let mut stmt = tx.prepare("INSERT INTO stem_activity (track_id, stem, start_s, end_s) VALUES (?1, ?2, ?3, ?4)")?;
            for a in activity {
                stmt.execute(params![track_id, a.stem, a.start_s, a.end_s])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn analysis(&self, track_id: i64) -> Result<Option<Analysis>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT key, key_confidence, tuning_cents, loudness_lufs, peak_db, bpm FROM analysis WHERE track_id = ?1",
                [track_id],
                |r| {
                    Ok(Analysis {
                        key: r.get(0)?,
                        key_confidence: r.get(1)?,
                        tuning_cents: r.get(2)?,
                        loudness_lufs: r.get(3)?,
                        peak_db: r.get(4)?,
                        bpm: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn beats(&self, track_id: i64) -> Result<Vec<Beat>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT time_s, downbeat FROM beats WHERE track_id = ?1 ORDER BY time_s")?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(Beat {
                    time_s: r.get(0)?,
                    downbeat: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn chords(&self, track_id: i64) -> Result<Vec<Chord>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, start_s, end_s, label FROM chords WHERE track_id = ?1 ORDER BY start_s",
        )?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(Chord {
                    id: r.get(0)?,
                    start_s: r.get(1)?,
                    end_s: r.get(2)?,
                    label: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Stores a chord the user set: a new one, or with `id` an existing one that was renamed,
    /// moved or resized. Chords never overlap: whatever lies under the chord is cut back,
    /// split or removed. Returns the chord's id.
    pub fn put_chord(
        &self,
        track_id: i64,
        id: Option<i64>,
        start_s: f64,
        end_s: f64,
        label: &str,
    ) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let under: Vec<(i64, f64, f64, String)> = tx
            .prepare(
                "SELECT id, start_s, end_s, label FROM chords
                 WHERE track_id = ?1 AND end_s > ?2 AND start_s < ?3 AND id IS NOT ?4",
            )?
            .query_map(params![track_id, start_s, end_s, id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (other, a, b, other_label) in under {
            let (before, after) = (start_s - a > 1e-6, b - end_s > 1e-6);
            match (before, after) {
                (false, false) => {
                    tx.execute("DELETE FROM chords WHERE id = ?1", [other])?;
                }
                (true, false) => {
                    tx.execute(
                        "UPDATE chords SET end_s = ?2 WHERE id = ?1",
                        params![other, start_s],
                    )?;
                }
                (false, true) => {
                    tx.execute(
                        "UPDATE chords SET start_s = ?2 WHERE id = ?1",
                        params![other, end_s],
                    )?;
                }
                (true, true) => {
                    tx.execute(
                        "UPDATE chords SET end_s = ?2 WHERE id = ?1",
                        params![other, start_s],
                    )?;
                    tx.execute(
                        "INSERT INTO chords (track_id, start_s, end_s, label) VALUES (?1, ?2, ?3, ?4)",
                        params![track_id, end_s, b, other_label],
                    )?;
                }
            }
        }
        let id = match id {
            Some(id) => {
                tx.execute(
                    "UPDATE chords SET start_s = ?2, end_s = ?3, label = ?4 WHERE id = ?1",
                    params![id, start_s, end_s, label],
                )?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO chords (track_id, start_s, end_s, label) VALUES (?1, ?2, ?3, ?4)",
                    params![track_id, start_s, end_s, label],
                )?;
                tx.last_insert_rowid()
            }
        };
        tx.commit()?;
        Ok(id)
    }

    pub fn delete_chord(&self, id: i64) -> Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM chords WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Stores the detected notes, key changes and check findings of an analysis run, replacing
    /// those of an earlier run.
    pub fn save_analysis_details(
        &self,
        track_id: i64,
        notes: &[Note],
        key_changes: &[KeyChange],
        checks: &[Check],
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM notes WHERE track_id = ?1", [track_id])?;
        tx.execute("DELETE FROM key_changes WHERE track_id = ?1", [track_id])?;
        tx.execute("DELETE FROM checks WHERE track_id = ?1", [track_id])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO notes (track_id, stem, start_s, end_s, pitch, velocity) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for n in notes {
                stmt.execute(params![
                    track_id, n.stem, n.start_s, n.end_s, n.pitch, n.velocity
                ])?;
            }
            let mut stmt =
                tx.prepare("INSERT INTO key_changes (track_id, start_s, key) VALUES (?1, ?2, ?3)")?;
            for k in key_changes {
                stmt.execute(params![track_id, k.start_s, k.key])?;
            }
            let mut stmt = tx.prepare(
                "INSERT INTO checks (track_id, stem, kind, message) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for c in checks {
                stmt.execute(params![track_id, c.stem, c.kind, c.message])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// All notes of a track, ordered by stem and start.
    pub fn notes(&self, track_id: i64) -> Result<Vec<Note>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT stem, start_s, end_s, pitch, velocity FROM notes WHERE track_id = ?1 ORDER BY stem, start_s, pitch",
        )?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(Note {
                    stem: r.get(0)?,
                    start_s: r.get(1)?,
                    end_s: r.get(2)?,
                    pitch: r.get(3)?,
                    velocity: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn key_changes(&self, track_id: i64) -> Result<Vec<KeyChange>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT start_s, key FROM key_changes WHERE track_id = ?1 ORDER BY start_s")?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(KeyChange {
                    start_s: r.get(0)?,
                    key: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn checks(&self, track_id: i64) -> Result<Vec<Check>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT stem, kind, message FROM checks WHERE track_id = ?1 ORDER BY rowid")?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(Check {
                    stem: r.get(0)?,
                    kind: r.get(1)?,
                    message: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Stores the transcribed lyrics of a track, replacing earlier ones.
    pub fn save_lyrics(
        &self,
        track_id: i64,
        language: &str,
        model: &str,
        words: &[Word],
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM lyrics WHERE track_id = ?1", [track_id])?;
        tx.execute(
            "INSERT OR REPLACE INTO lyrics_info (track_id, language, model) VALUES (?1, ?2, ?3)",
            params![track_id, language, model],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO lyrics (track_id, start_s, end_s, text, line_start) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for w in words {
                stmt.execute(params![track_id, w.start_s, w.end_s, w.text, w.line_start])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn lyrics(&self, track_id: i64) -> Result<Vec<Word>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT start_s, end_s, text, line_start FROM lyrics WHERE track_id = ?1 ORDER BY start_s",
        )?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(Word {
                    start_s: r.get(0)?,
                    end_s: r.get(1)?,
                    text: r.get(2)?,
                    line_start: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// `(language, model)` of the stored lyrics; `None` if the song was never transcribed.
    pub fn lyrics_info(&self, track_id: i64) -> Result<Option<(String, String)>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT language, model FROM lyrics_info WHERE track_id = ?1",
                [track_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn stem_activity(&self, track_id: i64) -> Result<Vec<StemActivity>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT stem, start_s, end_s FROM stem_activity WHERE track_id = ?1 ORDER BY stem, start_s")?;
        let rows = stmt
            .query_map([track_id], |r| {
                Ok(StemActivity {
                    stem: r.get(0)?,
                    start_s: r.get(1)?,
                    end_s: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, title: &str, artist: &str) -> NewTrack {
        NewTrack {
            path: path.into(),
            title: title.into(),
            artist: artist.into(),
            duration_s: 180.0,
            ..Default::default()
        }
    }

    #[test]
    fn upsert_and_search() {
        let s = Store::open_in_memory().unwrap();
        let a = s
            .upsert_track(&track("/m/a.mp3", "Blue Monday", "New Order"))
            .unwrap();
        let b = s
            .upsert_track(&track("/m/b.mp3", "Monday Morning", "Fleetwood Mac"))
            .unwrap();
        assert_ne!(a, b);
        assert_eq!(s.search_tracks("").unwrap().len(), 2);
        assert_eq!(s.search_tracks("mond").unwrap().len(), 2);
        assert_eq!(s.search_tracks("mond order").unwrap().len(), 1);
        assert_eq!(s.search_tracks("fleet").unwrap()[0].id, b);
        assert!(s.search_tracks("\"(*").unwrap().len() == 2); // punctuation only = empty query

        // re-scan with changed tags keeps the id and updates the index
        let a2 = s
            .upsert_track(&track("/m/a.mp3", "Temptation", "New Order"))
            .unwrap();
        assert_eq!(a, a2);
        assert_eq!(s.search_tracks("blue").unwrap().len(), 0);
        assert_eq!(s.search_tracks("tempt").unwrap().len(), 1);
    }

    #[test]
    fn missing_tracks_are_hidden_and_come_back() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        s.upsert_track(&track("/m/b.mp3", "B", "")).unwrap();
        s.upsert_track(&track("/other/c.mp3", "C", "")).unwrap();
        let seen = [PathBuf::from("/m/a.mp3")].into_iter().collect();
        assert_eq!(s.mark_missing_except(Path::new("/m"), &seen).unwrap(), 1);
        assert_eq!(s.search_tracks("").unwrap().len(), 2);
        s.upsert_track(&track("/m/b.mp3", "B", "")).unwrap();
        assert_eq!(s.search_tracks("").unwrap().len(), 3);
        // a folder was removed from the library
        assert_eq!(s.mark_missing_outside(&[PathBuf::from("/m")]).unwrap(), 1);
        assert_eq!(s.search_tracks("").unwrap().len(), 2);
    }

    #[test]
    fn separations_and_mix_state() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        assert!(!s.track(id).unwrap().unwrap().separated);
        assert!(s.separation_for_track(id).unwrap().is_none());
        let stems = vec![
            ("drums".to_string(), PathBuf::from("/s/drums.flac")),
            ("bass".to_string(), PathBuf::from("/s/bass.flac")),
        ];
        s.save_separation(id, "htdemucs", &stems).unwrap();
        s.save_separation(id, "htdemucs", &stems).unwrap(); // replaces
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs"]);
        s.save_separation(id, "htdemucs_6s", &stems[..1]).unwrap();
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs_6s", "htdemucs"]);
        assert_eq!(
            s.separation(id, None).unwrap().unwrap().model,
            "htdemucs_6s"
        );
        assert_eq!(
            s.separation(id, Some("htdemucs"))
                .unwrap()
                .unwrap()
                .stems
                .len(),
            2
        );
        assert!(s.separation(id, Some("htdemucs_ft")).unwrap().is_none());
        s.save_separation(id, "htdemucs", &stems).unwrap(); // most recent again
        let sep = s.separation_for_track(id).unwrap().unwrap();
        assert_eq!(
            sep.stems
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["drums", "bass"]
        );
        s.update_stem_mix(sep.stems[1].id, -6.0, true, false)
            .unwrap();
        let sep = s.separation_for_track(id).unwrap().unwrap();
        assert_eq!(
            (
                sep.stems[1].gain_db,
                sep.stems[1].muted,
                sep.stems[1].soloed
            ),
            (-6.0, true, false)
        );
        assert!(s.track(id).unwrap().unwrap().separated);
    }

    #[test]
    fn tempo_map_and_sections_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        assert_eq!(s.load_tempo_map(id).unwrap(), TempoMap::default());
        let mut map = TempoMap::new(0.42, 93.5, 3, 4);
        map.set_tempo(16, 140.0);
        map.set_signature(8, 7, 8);
        s.save_tempo_map(id, &map).unwrap();
        assert_eq!(s.load_tempo_map(id).unwrap(), map);

        let mut sec = s.insert_section(id, "Verse", 10.0, 20.0, 1).unwrap();
        s.insert_section(id, "Intro", 0.0, 10.0, 0).unwrap();
        sec.name = "Verse 1".into();
        s.update_section(&sec).unwrap();
        let list = s.sections(id).unwrap();
        assert_eq!(
            list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["Intro", "Verse 1"]
        );
        s.delete_section(sec.id).unwrap();
        assert_eq!(s.sections(id).unwrap().len(), 1);
    }

    #[test]
    fn analysis_roundtrip_and_replacement() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        assert!(s.analysis(id).unwrap().is_none());
        assert!(!s.has_tempo_map(id).unwrap());
        s.save_tempo_map(id, &TempoMap::default()).unwrap();
        assert!(s.has_tempo_map(id).unwrap());

        let analysis = Analysis {
            key: "A minor".into(),
            key_confidence: 0.2,
            tuning_cents: -12.0,
            loudness_lufs: Some(-9.5),
            peak_db: -0.1,
            bpm: Some(128.0),
        };
        let beats = [
            Beat {
                time_s: 0.5,
                downbeat: true,
            },
            Beat {
                time_s: 1.0,
                downbeat: false,
            },
        ];
        let chords = [Chord {
            id: 0,
            start_s: 0.5,
            end_s: 2.5,
            label: "Am".into(),
        }];
        let activity = [StemActivity {
            stem: "vocals".into(),
            start_s: 10.0,
            end_s: 20.0,
        }];
        s.save_analysis(id, &analysis, &beats, &activity).unwrap();
        s.save_chords(id, &chords).unwrap();
        s.save_analysis(
            id,
            &Analysis {
                loudness_lufs: None,
                bpm: None,
                ..analysis.clone()
            },
            &beats,
            &activity,
        )
        .unwrap();
        let got = s.analysis(id).unwrap().unwrap();
        assert_eq!(
            (got.key.as_str(), got.loudness_lufs, got.bpm),
            ("A minor", None, None)
        );
        assert_eq!(s.beats(id).unwrap(), beats);
        let got = s.chords(id).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].start_s, got[0].end_s, got[0].label.as_str()),
            (0.5, 2.5, "Am")
        );
        assert_eq!(s.stem_activity(id).unwrap(), activity);
    }

    /// Chords as `(start, end, label)`.
    fn chord_list(s: &Store, id: i64) -> Vec<(f64, f64, String)> {
        s.chords(id)
            .unwrap()
            .into_iter()
            .map(|c| (c.start_s, c.end_s, c.label))
            .collect()
    }

    fn detected_chords(labels: &[&str]) -> Vec<Chord> {
        labels
            .iter()
            .enumerate()
            .map(|(i, l)| Chord {
                id: 0,
                start_s: i as f64 * 2.0,
                end_s: (i + 1) as f64 * 2.0,
                label: l.to_string(),
            })
            .collect()
    }

    fn save_chords(s: &Store, id: i64, chords: &[Chord]) {
        s.save_chords(id, chords).unwrap();
    }

    #[test]
    fn the_users_chords_cut_into_what_lies_under_them() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        save_chords(&s, id, &detected_chords(&["C", "F", "G"])); // 0–2, 2–4, 4–6

        // A new chord over the end of one and the start of the next.
        let am = s.put_chord(id, None, 1.0, 3.0, "Am").unwrap();
        let c = |a: f64, b: f64, l: &str| (a, b, l.to_string());
        assert_eq!(
            chord_list(&s, id),
            [
                c(0.0, 1.0, "C"),
                c(1.0, 3.0, "Am"),
                c(3.0, 4.0, "F"),
                c(4.0, 6.0, "G")
            ]
        );
        // Inside one chord: that one is split. Over a whole chord: that one goes.
        s.put_chord(id, None, 4.5, 5.0, "G7").unwrap();
        s.put_chord(id, Some(am), 1.0, 4.0, "Am").unwrap();
        assert_eq!(
            chord_list(&s, id),
            [
                c(0.0, 1.0, "C"),
                c(1.0, 4.0, "Am"),
                c(4.0, 4.5, "G"),
                c(4.5, 5.0, "G7"),
                c(5.0, 6.0, "G")
            ]
        );
        // Renaming a chord changes nothing else.
        let first = s.chords(id).unwrap()[0].clone();
        s.put_chord(id, Some(first.id), first.start_s, first.end_s, "Cmaj7")
            .unwrap();
        assert_eq!(chord_list(&s, id)[0], c(0.0, 1.0, "Cmaj7"));
        assert_eq!(chord_list(&s, id).len(), 5);
        // Touching is not overlapping.
        s.put_chord(id, Some(am), 1.0, 4.0, "A").unwrap();
        assert_eq!(chord_list(&s, id).len(), 5);
    }

    #[test]
    fn saving_chords_replaces_all_of_them_whoever_made_them() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        let labels = |s: &Store| -> Vec<String> {
            s.chords(id).unwrap().into_iter().map(|c| c.label).collect()
        };
        save_chords(&s, id, &detected_chords(&["C", "F", "G"]));
        // The user's chords are chords like any other ...
        s.put_chord(id, None, 1.0, 3.0, "Am").unwrap();
        s.put_chord(id, None, 4.0, 6.0, NO_CHORD).unwrap();
        assert_eq!(labels(&s), ["C", "Am", "F", NO_CHORD]);
        // ... and saving a new set takes all of them and leaves exactly the new ones.
        save_chords(&s, id, &detected_chords(&["D", "E"]));
        assert_eq!(labels(&s), ["D", "E"]);
    }

    #[test]
    fn details_lyrics_and_stem_view_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        let notes = [
            Note {
                stem: "bass".into(),
                start_s: 1.0,
                end_s: 1.5,
                pitch: 40,
                velocity: 0.7,
            },
            Note {
                stem: "drums".into(),
                start_s: 0.5,
                end_s: 0.55,
                pitch: DRUM_KICK,
                velocity: 1.0,
            },
        ];
        let keys = [
            KeyChange {
                start_s: 0.0,
                key: "A minor".into(),
            },
            KeyChange {
                start_s: 90.0,
                key: "B minor".into(),
            },
        ];
        let checks = [Check {
            stem: "piano".into(),
            kind: "silent".into(),
            message: "Nearly silent".into(),
        }];
        s.save_analysis_details(id, &notes, &keys, &checks).unwrap();
        s.save_analysis_details(id, &notes, &keys, &checks).unwrap(); // replaces
        assert_eq!(s.notes(id).unwrap(), notes);
        assert_eq!(s.key_changes(id).unwrap(), keys);
        assert_eq!(s.checks(id).unwrap(), checks);

        assert!(s.lyrics_info(id).unwrap().is_none());
        let words = [
            Word {
                start_s: 3.0,
                end_s: 3.4,
                text: "Hold".into(),
                line_start: true,
            },
            Word {
                start_s: 3.4,
                end_s: 3.9,
                text: "on".into(),
                line_start: false,
            },
        ];
        s.save_lyrics(id, "en", "whisper", &words).unwrap();
        s.save_lyrics(id, "en", "whisper", &words).unwrap();
        assert_eq!(s.lyrics(id).unwrap(), words);
        assert_eq!(
            s.lyrics_info(id).unwrap(),
            Some(("en".to_string(), "whisper".to_string()))
        );

        s.save_separation(id, "htdemucs", &[("vocals".into(), "/s/v.flac".into())])
            .unwrap();
        let stem = s.separation_for_track(id).unwrap().unwrap().stems[0].clone();
        assert_eq!((stem.view.as_str(), stem.show_lyrics), ("wave", true));
        s.update_stem_view(stem.id, "notes", false).unwrap();
        let stem = s.separation_for_track(id).unwrap().unwrap().stems[0].clone();
        assert_eq!((stem.view.as_str(), stem.show_lyrics), ("notes", false));
    }

    #[test]
    fn replacing_sections_replaces_all_of_them_whoever_made_them() {
        let s = Store::open_in_memory().unwrap();
        let id = s.upsert_track(&track("/m/a.mp3", "A", "")).unwrap();
        let detected = |names: &[&str]| -> Vec<AutoSection> {
            names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    (
                        n.to_string(),
                        i as f64 * 10.0,
                        (i + 1) as f64 * 10.0,
                        i as u32,
                    )
                })
                .collect()
        };
        let names = |s: &Store| -> Vec<String> {
            s.sections(id)
                .unwrap()
                .into_iter()
                .map(|x| x.name)
                .collect()
        };
        s.replace_sections(id, &detected(&["A", "B", "A"])).unwrap();

        // Editing a section changes that section and nothing about the others.
        let mut first = s.sections(id).unwrap()[0].clone();
        first.name = "Intro".into();
        s.update_section(&first).unwrap();
        s.insert_section(id, "Mine", 30.0, 40.0, 3).unwrap();
        assert_eq!(names(&s), ["Intro", "B", "A", "Mine"]);

        // Replacing takes all of them, edited or not, and leaves exactly the new ones.
        s.replace_sections(id, &detected(&["X", "Y"])).unwrap();
        assert_eq!(names(&s), ["X", "Y"]);
    }
}
