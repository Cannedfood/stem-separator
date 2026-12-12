//! The library: which songs there are (SQLite), and what is known about each of them (files
//! in the song's folder in the stems dir of its library folder, see [`song_files`]).
//!
//! The database only lists the music files that were scanned; it is a cache, which a scan
//! of the library folders makes again. Everything the app makes for a
//! song or the user edits (stems, mixer state, tempo map, sections, chords, analysis results,
//! notes, lyrics) is in the song's folder, and the folders are what is looked at: the
//! database holds no reference to them. A song whose folder is deleted is a song that was
//! never opened.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

mod analysis_steps;
pub mod song_files;
mod songs;

use crate::settings::LibraryFolder;
use songs::Songs;
pub use songs::{SongUsage, dir_size};

/// What the database holds: the music files of the library and the index for the search bar.
const SCHEMA: &str = "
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
        missing INTEGER NOT NULL DEFAULT 0,
        album_artist TEXT NOT NULL DEFAULT '',
        track_no INTEGER NOT NULL DEFAULT 0,
        disc_no INTEGER NOT NULL DEFAULT 0,
        year INTEGER NOT NULL DEFAULT 0,
        genre TEXT NOT NULL DEFAULT '',
        cover TEXT NOT NULL DEFAULT ''
    );
    CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album, album_artist, genre, tokenize = 'unicode61 remove_diacritics 2');
";

/// `PRAGMA user_version` of a database in this layout. A change to the schema raises it by
/// one and adds the step that brings a database of the version before to it to
/// [`MIGRATIONS`]; [`SCHEMA`] always describes the newest layout, for a new database.
const VERSION: i64 = FIRST_VERSION + MIGRATIONS.len() as i64;

/// The oldest version [`MIGRATIONS`] starts from. Versions 1 to 3 were made while the app
/// was still developed without users; such a database is set aside, not converted.
const FIRST_VERSION: i64 = 4;

/// SQL that takes a database from one version to the next: entry 0 from [`FIRST_VERSION`]
/// to the one after it, and so on. They run in one transaction with the new version number,
/// so a start that is interrupted leaves the database as it was. A change to the song
/// files in the song folders is not for here: those carry their own number,
/// [`song_files::FORMAT`].
const MIGRATIONS: &[&str] = &[
    // 4 -> 5: album artist, track and disc number, year, genre and cover. `mtime = 0`
    // makes the next scan read every file's tags again, which fills them in.
    "ALTER TABLE tracks ADD COLUMN album_artist TEXT NOT NULL DEFAULT '';
     ALTER TABLE tracks ADD COLUMN track_no INTEGER NOT NULL DEFAULT 0;
     ALTER TABLE tracks ADD COLUMN disc_no INTEGER NOT NULL DEFAULT 0;
     ALTER TABLE tracks ADD COLUMN year INTEGER NOT NULL DEFAULT 0;
     ALTER TABLE tracks ADD COLUMN genre TEXT NOT NULL DEFAULT '';
     ALTER TABLE tracks ADD COLUMN cover TEXT NOT NULL DEFAULT '';
     UPDATE tracks SET mtime = 0;
     DROP TABLE tracks_fts;
     CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album, album_artist, genre, tokenize = 'unicode61 remove_diacritics 2');
     INSERT INTO tracks_fts (rowid, title, artist, album, album_artist, genre)
         SELECT id, title, artist, album, '', '' FROM tracks;",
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
    /// Who the album is by, where that differs from the song's artist (a compilation).
    pub album_artist: String,
    /// Place on the album and which disc, 0 if not known.
    pub track_no: u32,
    pub disc_no: u32,
    /// 0 if not known.
    pub year: u32,
    pub genre: String,
    /// File name of the cover in the covers folder (`covers::store_cover`), or empty.
    pub cover: String,
}

/// The order tracks are listed in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TrackOrder {
    Title,
    /// By artist (the album's, where it has one), then album, disc and track number.
    #[default]
    Artist,
    /// By album, then disc and track number.
    Album,
    /// What was added last comes first.
    Added,
}

impl TrackOrder {
    pub const ALL: [TrackOrder; 4] = [
        TrackOrder::Title,
        TrackOrder::Artist,
        TrackOrder::Album,
        TrackOrder::Added,
    ];

    /// The name in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            TrackOrder::Title => "title",
            TrackOrder::Artist => "artist",
            TrackOrder::Album => "album",
            TrackOrder::Added => "added",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|order| order.key() == key)
            .unwrap_or_default()
    }

    // What has no artist or no album comes last, not first.
    fn sql(self) -> &'static str {
        match self {
            TrackOrder::Title => "t.title COLLATE NOCASE, t.artist COLLATE NOCASE",
            TrackOrder::Artist => {
                "coalesce(nullif(t.album_artist, ''), t.artist) = '',
                 coalesce(nullif(t.album_artist, ''), t.artist) COLLATE NOCASE,
                 t.album = '', t.album COLLATE NOCASE, t.disc_no, t.track_no,
                 t.title COLLATE NOCASE"
            }
            TrackOrder::Album => {
                "t.album = '', t.album COLLATE NOCASE,
                 coalesce(nullif(t.album_artist, ''), t.artist) COLLATE NOCASE,
                 t.disc_no, t.track_no, t.title COLLATE NOCASE"
            }
            TrackOrder::Added => "t.added_at DESC, t.id DESC",
        }
    }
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
    pub album_artist: String,
    /// Place on the album and which disc, 0 if not known.
    pub track_no: u32,
    pub disc_no: u32,
    /// 0 if not known.
    pub year: u32,
    pub genre: String,
    /// The cover as a small picture file, if the song has one.
    pub cover: Option<PathBuf>,
}

impl Track {
    /// Who the album is by: its album artist, else the song's artist.
    pub fn album_artist_or_artist(&self) -> &str {
        if self.album_artist.is_empty() {
            &self.artist
        } else {
            &self.album_artist
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stem {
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
    pub track_id: i64,
    pub model: String,
    pub stems: Vec<Stem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    /// Tells the sections of one song apart; no chord of the song has the same id.
    pub id: i64,
    #[serde(skip)]
    pub track_id: i64,
    pub name: String,
    pub start_s: f64,
    pub end_s: f64,
    /// Index into the UI's section palette.
    pub color: u32,
}

/// Song-level results of the automatic analysis.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Analysis {
    /// E.g. "A minor"; empty if no key was found.
    pub key: String,
    /// How clearly the key stood out from the runner-up (about 0 to 0.5).
    pub key_confidence: f64,
    /// Deviation from A = 440 Hz in cents.
    pub tuning_cents: f64,
    /// Integrated loudness (EBU R 128); `None` for silence.
    pub loudness_lufs: Option<f64>,
    /// Peak of the song: its true peak in dBTP (the highest value of the signal on or between
    /// its samples) if `peak_is_true`, else its highest sample in dBFS.
    pub peak_db: f64,
    /// Whether `peak_db` is a true peak. Songs whose levels were measured before the app
    /// measured true peaks have a sample peak, until their levels are measured again.
    pub peak_is_true: bool,
    /// Main tempo; `None` if no beats were detected.
    pub bpm: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Chord {
    /// Tells the chords of one song apart; ignored when the chords of an analysis run are
    /// stored.
    pub id: i64,
    pub start_s: f64,
    pub end_s: f64,
    /// Free text, such as `Am` or `F#`; [`NO_CHORD`] where the user says there is none.
    pub label: String,
}

/// Label of a chord the user put where nothing should be detected.
pub const NO_CHORD: &str = "N.C.";

/// A stretch of time in which a stem plays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StemActivity {
    pub stem: String,
    pub start_s: f64,
    pub end_s: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Beat {
    pub time_s: f64,
    pub downbeat: bool,
}

/// A detected note of one stem. For the drums, `pitch` is the General MIDI drum number
/// ([`DRUM_KICK`], [`DRUM_SNARE`], [`DRUM_HAT`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// In `notes.json` the notes are grouped by stem instead.
    #[serde(skip)]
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
/// An open hi-hat and a crash cymbal: kinds of [`DRUM_HAT`] that ring.
pub const DRUM_OPEN_HAT: u8 = 46;
pub const DRUM_CRASH: u8 = 49;
/// A tom of any size, and a ride cymbal.
pub const DRUM_TOM: u8 = 45;
pub const DRUM_RIDE: u8 = 51;

/// From `start_s` on (until the next change) the song is in `key`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyChange {
    pub start_s: f64,
    pub key: String,
}

/// From `start_s` to `end_s` the drums play something close to the beat called `name`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DrumBeat {
    pub start_s: f64,
    pub end_s: f64,
    pub name: String,
    /// How close, from 0 (not at all) to 1 (exactly that beat).
    pub similarity: f64,
}

/// Something a quality check found. `stem` is empty for a finding about the whole song.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub stem: String,
    /// `clipping`, `silent` or `bleed`.
    pub kind: String,
    pub message: String,
}

/// One sung word.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    songs: Mutex<Songs>,
    /// Bumped when the song folders were found changed by something other than this store.
    songs_generation: AtomicU64,
    /// Where the covers are kept (`covers.rs`).
    covers_dir: PathBuf,
}

const TRACK_COLUMNS: &str = "t.id, t.path, t.title, t.artist, t.album, t.duration_s, t.missing, \
     t.album_artist, t.track_no, t.disc_no, t.year, t.genre, t.cover";

/// A track as the database has it; whether it has stems is for the song folders to say.
fn track_from_row(row: &rusqlite::Row) -> rusqlite::Result<Track> {
    Ok(Track {
        id: row.get(0)?,
        path: PathBuf::from(row.get::<_, String>(1)?),
        title: row.get(2)?,
        artist: row.get(3)?,
        album: row.get(4)?,
        duration_s: row.get(5)?,
        missing: row.get(6)?,
        separated: false,
        album_artist: row.get(7)?,
        track_no: row.get(8)?,
        disc_no: row.get(9)?,
        year: row.get(10)?,
        genre: row.get(11)?,
        // The file's name; `Store::finish` makes it a path.
        cover: Some(row.get::<_, String>(12)?)
            .filter(|name| !name.is_empty())
            .map(PathBuf::from),
    })
}

impl Store {
    /// Opens the library: the database at `path`, and the song folders in the stems dirs of
    /// the library folders.
    #[profiling::function]
    pub fn open(path: &Path, folders: &[LibraryFolder]) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let open = || Connection::open(path).with_context(|| format!("opening {}", path.display()));
        let mut conn = open()?;
        let version = Self::version(&conn)?;
        if (1..FIRST_VERSION).contains(&version) {
            // From before there were migrations: start a new database next to it. The list
            // of music files comes back with the next scan of the library folders.
            drop(conn);
            let aside = path.with_extension(format!("v{version}.db"));
            std::fs::rename(path, &aside)
                .with_context(|| format!("setting aside {}", path.display()))?;
            for suffix in ["-wal", "-shm"] {
                let mut file = path.as_os_str().to_owned();
                file.push(suffix);
                std::fs::remove_file(file).ok();
            }
            conn = open()?;
        }
        let covers = path
            .parent()
            .map(|dir| dir.join("covers"))
            .unwrap_or_else(|| PathBuf::from("covers"));
        Self::init(conn, Songs::new(folders.to_vec(), None), covers)
    }

    fn version(conn: &Connection) -> Result<i64> {
        Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// A library that is gone when the store is dropped: the database in memory, the song
    /// folders in a temporary folder.
    /// Lets go of the library database's file, so that it can be deleted (on Windows an
    /// open file cannot be). Nothing of the library can be read after this: it is for the
    /// moment before the app closes.
    pub fn close_database(&self) -> Result<()> {
        *self.conn.lock() = Connection::open_in_memory()?;
        Ok(())
    }

    pub fn open_in_memory() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let covers = std::env::temp_dir().join(format!(
            "stem-covers-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        Self::init(Connection::open_in_memory()?, Songs::temporary(), covers)
    }

    fn init(mut conn: Connection, songs: Songs, covers_dir: PathBuf) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "foreign_keys", true)?;
        let version = Self::version(&conn)?;
        if version > VERSION {
            bail!(
                "the library database was made by a newer version of the app (database \
                 version {version}, this app knows up to {VERSION})"
            );
        }
        if version < VERSION {
            let tx = conn.transaction()?;
            if version == 0 {
                tx.execute_batch(SCHEMA)?;
            } else {
                for sql in &MIGRATIONS[(version - FIRST_VERSION) as usize..] {
                    tx.execute_batch(sql)?;
                }
            }
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.commit()?;
        }
        let store = Self {
            conn: Mutex::new(conn),
            songs: Mutex::new(songs),
            songs_generation: AtomicU64::new(0),
            covers_dir,
        };
        store.rescan_songs();
        Ok(store)
    }

    // ---- tracks -------------------------------------------------------------------------

    /// Inserts a track or refreshes its metadata (matched by path). Returns the track id.
    #[profiling::function]
    pub fn upsert_track(&self, t: &NewTrack) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let path = t.path.to_string_lossy();
        let id: i64 = tx.query_row(
            "INSERT INTO tracks (path, file_size, mtime, title, artist, album, duration_s, sample_rate, channels,
                 album_artist, track_no, disc_no, year, genre, cover)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(path) DO UPDATE SET file_size = ?2, mtime = ?3, title = ?4, artist = ?5, album = ?6,
                 duration_s = ?7, sample_rate = ?8, channels = ?9, album_artist = ?10, track_no = ?11,
                 disc_no = ?12, year = ?13, genre = ?14, cover = ?15, missing = 0
             RETURNING id",
            params![
                path, t.file_size as i64, t.mtime, t.title, t.artist, t.album, t.duration_s, t.sample_rate,
                t.channels, t.album_artist, t.track_no, t.disc_no, t.year, t.genre, t.cover
            ],
            |r| r.get(0),
        )?;
        tx.execute("DELETE FROM tracks_fts WHERE rowid = ?1", [id])?;
        tx.execute(
            "INSERT INTO tracks_fts (rowid, title, artist, album, album_artist, genre)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, t.title, t.artist, t.album, t.album_artist, t.genre],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// `(file_size, mtime)` of a known, non-missing track; used to skip unchanged files when scanning.
    #[profiling::function]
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

    #[profiling::function]
    pub fn track(&self, id: i64) -> Result<Option<Track>> {
        let mut track = self.track_row(id)?;
        if let Some(t) = &mut track {
            self.finish(t, &self.songs.lock());
        }
        Ok(track)
    }

    /// Adds to a track from the database what the database does not hold.
    fn finish(&self, track: &mut Track, songs: &Songs) {
        track.separated = songs.has_stems(&track.path);
        track.cover = track.cover.take().map(|name| self.covers_dir.join(name));
    }

    /// Where the covers are kept.
    pub fn covers_dir(&self) -> &Path {
        &self.covers_dir
    }

    /// Deletes the covers no track uses any more. Returns how many.
    #[profiling::function]
    pub fn prune_covers(&self) -> Result<usize> {
        let used: std::collections::HashSet<String> = {
            let conn = self.conn.lock();
            let mut stmt = conn.prepare(
                // A file that comes back is read again, and its cover with it.
                "SELECT DISTINCT cover FROM tracks WHERE cover != '' AND missing = 0",
            )?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        Ok(crate::covers::prune(&self.covers_dir, &used))
    }

    /// The track as the database has it, without looking at its folder.
    fn track_row(&self, id: i64) -> Result<Option<Track>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                &format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.id = ?1"),
                [id],
                track_from_row,
            )
            .optional()?)
    }

    fn known_track(&self, id: i64) -> Result<Track> {
        self.track_row(id)?
            .ok_or_else(|| anyhow!("track {id} is not in the library"))
    }

    #[profiling::function]
    pub fn track_count(&self) -> Result<u64> {
        Ok(self
            .conn
            .lock()
            .query_row("SELECT count(*) FROM tracks WHERE missing = 0", [], |r| {
                r.get::<_, i64>(0)
            })? as u64)
    }

    /// Lists tracks matching `query` (prefix match on every word over title, artist, album,
    /// album artist and genre); an empty query lists everything.
    #[profiling::function]
    pub fn search_tracks(&self, query: &str) -> Result<Vec<Track>> {
        self.search_tracks_by(query, TrackOrder::default())
    }

    /// `search_tracks` in a chosen order.
    #[profiling::function]
    pub fn search_tracks_by(&self, query: &str, order: TrackOrder) -> Result<Vec<Track>> {
        let mut rows = self.search_rows(query, order)?;
        let songs = self.songs.lock();
        for t in &mut rows {
            self.finish(t, &songs);
        }
        Ok(rows)
    }

    fn search_rows(&self, query: &str, order: TrackOrder) -> Result<Vec<Track>> {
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
        let order = format!("ORDER BY {}", order.sql());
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
    #[profiling::function]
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
    #[profiling::function]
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempo::TempoMap;

    impl Store {
        /// Where a store that is gone when it is dropped keeps its song folders.
        fn stems_dir(&self) -> PathBuf {
            self.songs
                .lock()
                .temporary
                .clone()
                .expect("a temporary store")
        }
    }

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

    /// A store with one song that has no folder yet.
    fn one_song() -> (Store, i64) {
        let s = Store::open_in_memory().unwrap();
        let id = s
            .upsert_track(&track("/m/a.mp3", "Under Pressure", "Queen"))
            .unwrap();
        (s, id)
    }

    /// Writes stem files where the store wants them and records them as a separation.
    fn separate(s: &Store, id: i64, model: &str, stems: &[&str]) -> PathBuf {
        let dir = s.separation_dir(id, model).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let rows: Vec<(String, PathBuf)> = stems
            .iter()
            .map(|stem| {
                let path = dir.join(format!("{stem}.flac"));
                std::fs::write(&path, format!("{stem} of {id}")).unwrap();
                (stem.to_string(), path)
            })
            .collect();
        s.save_separation(id, model, &rows).unwrap();
        dir
    }

    fn note(stem: &str, pitch: u8) -> Note {
        Note {
            stem: stem.into(),
            start_s: 1.0,
            end_s: 1.5,
            pitch,
            velocity: 0.7,
        }
    }

    fn word(text: &str) -> Word {
        Word {
            start_s: 3.0,
            end_s: 3.4,
            text: text.into(),
            line_start: true,
        }
    }

    /// Gives the song stems and something of every kind of data.
    fn fill(s: &Store, id: i64) {
        separate(s, id, "htdemucs", &["drums", "bass", "vocals"]);
        let mut map = TempoMap::new(0.42, 93.5, 3, 4);
        map.set_signature(8, 7, 8);
        s.save_tempo_map(id, &map).unwrap();
        s.insert_section(id, "Intro", 0.0, 10.0, 0).unwrap();
        s.put_chord(id, None, 0.0, 2.0, "Am").unwrap();
        let beat = Beat {
            time_s: 0.5,
            downbeat: true,
        };
        s.save_beats(id, &[beat], Some(93.5)).unwrap();
        s.save_key(id, "A minor", 0.3, -12.0).unwrap();
        let activity = StemActivity {
            stem: "bass".into(),
            start_s: 1.0,
            end_s: 2.0,
        };
        let check = Check {
            stem: "vocals".into(),
            kind: "clipping".into(),
            message: "clipped".into(),
        };
        s.save_levels(id, Some(-9.5), -0.1, &[activity], &[check])
            .unwrap();
        let key = KeyChange {
            start_s: 0.0,
            key: "A minor".into(),
        };
        s.save_key_changes(id, &[key]).unwrap();
        s.save_stem_notes(id, "bass", &[note("bass", 40)]).unwrap();
        s.save_lyrics(id, "en", "whisper", &[word("Pressure")])
            .unwrap();
        s.update_stem_mix(id, "htdemucs", "bass", -6.0, true, false)
            .unwrap();
    }

    /// Everything about the song is what it is for a song that was never opened.
    fn assert_never_opened(s: &Store, id: i64) {
        assert!(s.song_folder(id).unwrap().is_none());
        assert!(s.track(id).unwrap().is_none_or(|t| !t.separated));
        let listed = s.search_tracks("").unwrap();
        assert!(!listed.iter().any(|t| t.id == id && t.separated));
        assert!(s.separation_for_track(id).unwrap().is_none());
        assert!(s.separated_models(id).unwrap().is_empty());
        assert!(!s.has_tempo_map(id).unwrap());
        assert_eq!(s.load_tempo_map(id).unwrap(), TempoMap::default());
        assert!(s.sections(id).unwrap().is_empty());
        assert!(s.chords(id).unwrap().is_empty());
        assert!(s.analysis(id).unwrap().is_none());
        assert!(s.beats(id).unwrap().is_empty());
        assert!(s.notes(id).unwrap().is_empty());
        assert!(s.key_changes(id).unwrap().is_empty());
        assert!(s.checks(id).unwrap().is_empty());
        assert!(s.stem_activity(id).unwrap().is_empty());
        assert!(s.lyrics(id).unwrap().is_empty());
        assert!(s.lyrics_info(id).unwrap().is_none());
    }

    #[test]
    fn a_song_without_a_folder_reads_as_empty_and_reading_makes_no_folder() {
        let (s, id) = one_song();
        assert_never_opened(&s, id);
        assert_never_opened(&s, 999); // a track the library does not have
        assert!(!s.stems_dir().exists());
        assert!(s.take_reset_songs().unwrap().is_empty());
    }

    #[test]
    fn everything_about_a_song_is_in_its_folder() {
        let (s, id) = one_song();
        fill(&s, id);
        let dir = s.song_folder(id).unwrap().unwrap();
        assert_eq!(dir, s.stems_dir().join("m/a.mp3.stems"));
        let mut files: Vec<String> = walkdir::WalkDir::new(&dir)
            .into_iter()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                let rest = e.path().strip_prefix(&dir).unwrap();
                rest.to_string_lossy().replace('\\', "/")
            })
            .collect();
        files.sort();
        assert_eq!(
            files,
            [
                "beats.json",
                "htdemucs/bass.flac",
                "htdemucs/drums.flac",
                "htdemucs/separation.json",
                "htdemucs/vocals.flac",
                "lyrics.json",
                "notes.json",
                "song.json"
            ]
        );
        // Another program can read it: plain JSON that says which music file it is about.
        let song: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("song.json")).unwrap()).unwrap();
        assert_eq!(song["format"], 1);
        assert_eq!(song["source"]["path"], "/m/a.mp3");
        assert_eq!(song["source"]["artist"], "Queen");
        assert_eq!(song["tempo"]["first_downbeat_s"], 0.42);
        assert_eq!(song["tempo"]["signatures"][1]["numerator"], 7);
        assert_eq!(song["chords"][0]["label"], "Am");
        assert_eq!(song["analysis"]["key"], "A minor");

        // A second store on the same folders (the app, started again) reads the same.
        let again = Store::open_in_memory().unwrap();
        again.songs.lock().temporary = Some(s.stems_dir());
        let id2 = again
            .upsert_track(&track("/m/other.mp3", "Other", ""))
            .unwrap();
        let id1 = again
            .upsert_track(&track("/m/a.mp3", "Under Pressure", "Queen"))
            .unwrap();
        again.rescan_songs();
        assert_never_opened(&again, id2);
        assert!(again.track(id1).unwrap().unwrap().separated);
        assert_eq!(
            again.load_tempo_map(id1).unwrap(),
            s.load_tempo_map(id).unwrap()
        );
        assert_eq!(again.sections(id1).unwrap()[0].name, "Intro");
        assert_eq!(again.sections(id1).unwrap()[0].track_id, id1);
        assert_eq!(again.chords(id1).unwrap(), s.chords(id).unwrap());
        assert_eq!(again.analysis(id1).unwrap(), s.analysis(id).unwrap());
        assert_eq!(again.analysis(id1).unwrap().unwrap().bpm, Some(93.5));
        assert_eq!(again.beats(id1).unwrap().len(), 1);
        assert_eq!(again.notes(id1).unwrap(), [note("bass", 40)]);
        assert_eq!(again.lyrics(id1).unwrap(), [word("Pressure")]);
        assert_eq!(
            again.lyrics_info(id1).unwrap(),
            Some(("en".to_string(), "whisper".to_string()))
        );
        assert_eq!(again.key_changes(id1).unwrap().len(), 1);
        assert_eq!(again.checks(id1).unwrap()[0].kind, "clipping");
        assert_eq!(again.stem_activity(id1).unwrap()[0].stem, "bass");
        let bass = &again.separation_for_track(id1).unwrap().unwrap().stems[1];
        assert_eq!((bass.gain_db, bass.muted, bass.soloed), (-6.0, true, false));
        again.songs.lock().temporary = Some(PathBuf::from("/nowhere")); // the folder is `s`'s to remove
    }

    #[test]
    fn separations_and_mix_state() {
        let (s, id) = one_song();
        assert!(!s.track(id).unwrap().unwrap().separated);
        let dir = separate(&s, id, "htdemucs", &["drums", "bass"]);
        s.update_stem_mix(id, "htdemucs", "bass", -6.0, true, false)
            .unwrap();
        separate(&s, id, "htdemucs", &["drums", "bass"]); // replaces: the mix starts over
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs"]);
        assert_eq!(
            s.separation(id, None).unwrap().unwrap().stems[1].gain_db,
            0.0
        );
        separate(&s, id, "htdemucs_6s", &["drums"]);
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs_6s", "htdemucs"]);
        assert_eq!(
            s.separation(id, None).unwrap().unwrap().model,
            "htdemucs_6s"
        );
        let first = s.separation(id, Some("htdemucs")).unwrap().unwrap();
        assert_eq!(first.stems.len(), 2);
        assert_eq!(first.stems[0].path, dir.join("drums.flac"));
        assert!(s.separation(id, Some("htdemucs_ft")).unwrap().is_none());
        separate(&s, id, "htdemucs", &["drums", "bass"]); // most recent again
        let sep = s.separation_for_track(id).unwrap().unwrap();
        let names: Vec<&str> = sep.stems.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            (sep.model.as_str(), names),
            ("htdemucs", vec!["drums", "bass"])
        );
        s.update_stem_mix(id, "htdemucs", "bass", -6.0, true, false)
            .unwrap();
        s.update_stem_view(id, "htdemucs", "drums", "notes", false)
            .unwrap();
        let sep = s.separation_for_track(id).unwrap().unwrap();
        let (drums, bass) = (&sep.stems[0], &sep.stems[1]);
        assert_eq!((bass.gain_db, bass.muted, bass.soloed), (-6.0, true, false));
        assert_eq!((bass.view.as_str(), bass.show_lyrics), ("wave", true));
        assert_eq!((drums.view.as_str(), drums.show_lyrics), ("notes", false));
        assert_eq!(drums.gain_db, 0.0);
        // The other separation of the song has a mix of its own.
        assert!(
            !s.separation(id, Some("htdemucs_6s"))
                .unwrap()
                .unwrap()
                .stems[0]
                .muted
        );
        assert!(s.track(id).unwrap().unwrap().separated);
        assert!(s.search_tracks("").unwrap()[0].separated);
        // Stems that are not in the folder the store gave are not taken.
        let stray = [("drums".to_string(), PathBuf::from("/elsewhere/drums.flac"))];
        assert!(s.save_separation(id, "htdemucs", &stray).is_err());
    }

    #[test]
    fn one_folder_per_song_where_its_music_file_is() {
        let s = Store::open_in_memory().unwrap();
        let root = s.stems_dir();
        let a = s
            .upsert_track(&track("/m/Queen/a.mp3", "Under Pressure", "Queen"))
            .unwrap();
        let b = s
            .upsert_track(&track("/m/Queen/a.flac", "Under Pressure", "Queen"))
            .unwrap();
        let c = s
            .upsert_track(&track("/m/a.mp3", "Under Pressure", "Queen"))
            .unwrap();
        let folder = root.join("m/Queen/a.mp3.stems");
        assert_eq!(
            separate(&s, a, "htdemucs", &["drums"]),
            folder.join("htdemucs")
        );
        // Again, and with another model: the same song folder.
        assert_eq!(
            separate(&s, a, "htdemucs", &["drums"]),
            folder.join("htdemucs")
        );
        assert_eq!(
            separate(&s, a, "htdemucs_6s", &["drums"]),
            folder.join("htdemucs_6s")
        );
        // The same song as another file, and a file of the same name in another folder.
        assert_eq!(
            separate(&s, b, "htdemucs", &["drums"]),
            root.join("m/Queen/a.flac.stems/htdemucs")
        );
        assert_eq!(
            separate(&s, c, "htdemucs", &["drums"]),
            root.join("m/a.mp3.stems/htdemucs")
        );
        // Each song has its own data.
        s.insert_section(a, "A", 0.0, 1.0, 0).unwrap();
        s.insert_section(b, "B", 0.0, 1.0, 0).unwrap();
        assert_eq!(s.sections(a).unwrap()[0].name, "A");
        assert_eq!(s.sections(b).unwrap()[0].name, "B");
        assert!(s.sections(c).unwrap().is_empty());

        // A folder of the wanted name that is not a song's is left alone, unless it is empty.
        let d = s.upsert_track(&track("/m/d.mp3", "Taken", "")).unwrap();
        std::fs::create_dir_all(root.join("m/d.mp3.stems/htdemucs")).unwrap();
        assert_eq!(
            s.create_song_folder(d).unwrap(),
            root.join("m/d.mp3 (2).stems")
        );
        let e = s.upsert_track(&track("/m/e.mp3", "Empty", "")).unwrap();
        std::fs::create_dir_all(root.join("m/e.mp3.stems")).unwrap();
        assert_eq!(s.create_song_folder(e).unwrap(), root.join("m/e.mp3.stems"));
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"audio").unwrap();
    }

    #[test]
    fn each_library_folder_has_its_own_stems_dir_that_mirrors_it() {
        let dir = std::env::temp_dir().join(format!("stem-mirror-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        // One with its stems in the default place, one with them elsewhere, and one whose
        // stems dir is the library folder itself.
        let (plain, far, same) = (dir.join("plain"), dir.join("far"), dir.join("same"));
        let folders = [
            LibraryFolder::new(&plain),
            LibraryFolder {
                path: far.clone(),
                stems_dir: Some(dir.join("disk/stems of far")),
            },
            LibraryFolder {
                path: same.clone(),
                stems_dir: Some(same.clone()),
            },
        ];
        let db = dir.join("cache/library.db");
        let s = Store::open(&db, &folders).unwrap();
        let mut ids = Vec::new();
        for library in [&plain, &far, &same] {
            let file = library.join("Queen/Hot Space/Under Pressure.mp3");
            touch(&file);
            let name = file.to_string_lossy().into_owned();
            ids.push(
                s.upsert_track(&track(&name, "Under Pressure", "Queen"))
                    .unwrap(),
            );
        }
        let song = "Queen/Hot Space/Under Pressure.mp3.stems";
        let expected = [
            plain.join("stems").join(song),
            dir.join("disk/stems of far").join(song),
            // Next to the music file, which is still a file.
            same.join(song),
        ];
        for (id, folder) in ids.iter().zip(&expected) {
            assert_eq!(
                &separate(&s, *id, "htdemucs", &["drums"]),
                &folder.join("htdemucs")
            );
            assert!(s.track(*id).unwrap().unwrap().separated);
        }
        assert!(same.join("Queen/Hot Space/Under Pressure.mp3").is_file());
        assert_eq!(s.stems_dirs().len(), 3);

        // The app, started again, finds them all, however deep they are.
        drop(s);
        let s = Store::open(&db, &folders).unwrap();
        for (id, folder) in ids.iter().zip(&expected) {
            assert_eq!(s.song_folder(*id).unwrap().as_ref(), Some(folder));
            assert_eq!(s.separated_models(*id).unwrap(), ["htdemucs"]);
        }
        assert_eq!(s.disk_usage().unwrap().len(), 3);

        // A music file outside every library folder has nowhere to keep its data.
        let stray = s.upsert_track(&track("/elsewhere/x.mp3", "X", "")).unwrap();
        let refused = s.create_song_folder(stray).unwrap_err();
        assert!(
            format!("{refused:#}").contains("library folder"),
            "{refused:#}"
        );

        // The stems dir of a library folder is changed in the settings: nothing is moved,
        // and the song is one that was never opened until its folder is in the new place.
        let mut changed = folders.to_vec();
        changed[0].stems_dir = Some(dir.join("new place"));
        s.set_library_folders(&changed);
        assert!(s.song_folder(ids[0]).unwrap().is_none());
        assert!(expected[0].is_dir());
        assert!(s.song_folder(ids[1]).unwrap().is_some());
        s.set_library_folders(&folders);
        assert_eq!(s.song_folder(ids[0]).unwrap().as_ref(), Some(&expected[0]));

        // A song folder that is deleted takes the folders it leaves empty with it, but
        // never a folder of the library.
        s.remove_song_folder(&expected[0]).unwrap();
        assert!(plain.join("stems").is_dir() && !plain.join("stems/Queen").exists());
        s.remove_song_folder(&expected[2]).unwrap();
        assert!(same.join("Queen/Hot Space/Under Pressure.mp3").is_file());
        drop(s);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_folder_is_a_songs_by_its_song_file_not_by_its_name() {
        let (s, id) = one_song();
        let root = s.stems_dir();
        fill(&s, id);
        // Retagged: the folder stays, and the file says what the song is called now.
        let same = s
            .upsert_track(&track("/m/a.mp3", "Under Pressure (Live)", "Queen & Bowie"))
            .unwrap();
        assert_eq!(same, id);
        s.insert_section(id, "Outro", 10.0, 20.0, 1).unwrap();
        let dir = root.join("m/a.mp3.stems");
        assert_eq!(s.song_folder(id).unwrap(), Some(dir.clone()));
        let text = std::fs::read_to_string(dir.join("song.json")).unwrap();
        assert!(text.contains("Under Pressure (Live)") && text.contains("\"/m/a.mp3\""));

        // Renamed and moved by hand while the app runs: found again at the next look, with everything.
        std::fs::rename(&dir, root.join("My favourite")).unwrap();
        assert!(s.rescan_songs());
        assert_eq!(s.song_folder(id).unwrap(), Some(root.join("My favourite")));
        assert_eq!(s.sections(id).unwrap().len(), 2);
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs"]);
        assert!(
            s.take_reset_songs().unwrap().is_empty(),
            "renamed, not deleted"
        );

        // A copy of the folder names the same music file: the first by path is the song's,
        // and another song never gets either of them.
        let copy = root.join("A copy");
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::copy(root.join("My favourite/song.json"), copy.join("song.json")).unwrap();
        s.rescan_songs();
        assert_eq!(s.song_folder(id).unwrap(), Some(copy));
        assert!(s.separated_models(id).unwrap().is_empty());
        let other = s.upsert_track(&track("/m/b.mp3", "A copy", "")).unwrap();
        assert_eq!(
            s.create_song_folder(other).unwrap(),
            root.join("m/b.mp3.stems")
        );

        // A song file that cannot be read makes the folder nobody's; nothing is overwritten.
        std::fs::write(root.join("m/b.mp3.stems/song.json"), "{ oops").unwrap();
        s.rescan_songs();
        assert!(s.song_folder(other).unwrap().is_none());
        assert_eq!(
            s.create_song_folder(other).unwrap(),
            root.join("m/b.mp3 (2).stems")
        );
        assert_eq!(
            std::fs::read_to_string(root.join("m/b.mp3.stems/song.json")).unwrap(),
            "{ oops"
        );
    }

    #[test]
    fn a_deleted_folder_is_a_song_that_was_never_opened() {
        // Deleted while the app was closed: the next start finds nothing.
        let (s, id) = one_song();
        fill(&s, id);
        std::fs::remove_dir_all(s.song_folder(id).unwrap().unwrap()).unwrap();
        s.songs.lock().forget_everything(); // the app is started again
        s.rescan_songs();
        assert_never_opened(&s, id);

        // Deleted while the app runs, noticed by the next look at the stems dir.
        fill(&s, id);
        let generation = s.songs_generation();
        std::fs::remove_dir_all(s.song_folder(id).unwrap().unwrap()).unwrap();
        assert!(s.rescan_songs());
        assert_ne!(s.songs_generation(), generation);
        assert_eq!(s.take_reset_songs().unwrap(), [id]);
        assert!(s.take_reset_songs().unwrap().is_empty(), "reported once");
        assert_never_opened(&s, id);

        // Deleted while the app runs, noticed by whoever reads the song first.
        fill(&s, id);
        let generation = s.songs_generation();
        std::fs::remove_dir_all(s.song_folder(id).unwrap().unwrap()).unwrap();
        assert!(s.sections(id).unwrap().is_empty());
        assert_ne!(s.songs_generation(), generation);
        assert_eq!(s.take_reset_songs().unwrap(), [id]);
        assert_never_opened(&s, id);
        assert!(!s.rescan_songs(), "nothing left to notice");

        // Opened again, it starts from nothing: no data of before comes back.
        separate(&s, id, "htdemucs", &["drums"]);
        assert!(s.track(id).unwrap().unwrap().separated);
        assert!(s.sections(id).unwrap().is_empty() && s.analysis(id).unwrap().is_none());
        assert_eq!(
            s.separation_for_track(id).unwrap().unwrap().stems[0].gain_db,
            0.0
        );
    }

    #[test]
    fn a_folder_deleted_between_two_operations_is_not_brought_back() {
        let (s, id) = one_song();
        let root = s.stems_dir();
        let dir = s.create_song_folder(id).unwrap();
        s.save_beats(id, &[], Some(120.0)).unwrap();

        // The analysis is under way when the folder goes: what it finds next is refused,
        // whoever notices the deletion first.
        std::fs::remove_dir_all(&dir).unwrap();
        let refused = s.save_key(id, "A minor", 0.3, 0.0).unwrap_err();
        assert!(
            format!("{refused:#}").contains("was deleted"),
            "{refused:#}"
        );
        assert_eq!(s.take_reset_songs().unwrap(), [id]);
        let results: [Result<()>; 8] = [
            s.save_key(id, "A minor", 0.3, 0.0),
            s.save_beats(id, &[], None),
            s.save_levels(id, None, 0.0, &[], &[]),
            s.save_chords(id, &[]),
            s.save_key_changes(id, &[]),
            s.save_stem_notes(id, "bass", &[]),
            s.save_detected_tempo_map(id, &TempoMap::default()),
            s.replace_sections(id, &[]),
        ];
        assert!(results.iter().all(|r| r.is_err()));
        assert!(s.save_lyrics(id, "en", "whisper", &[]).is_err());
        assert!(s.save_separation(id, "htdemucs", &[]).is_err());
        assert!(
            s.update_stem_mix(id, "htdemucs", "bass", 0.0, false, false)
                .is_err()
        );
        let files = walkdir::WalkDir::new(&root)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file());
        assert_eq!(files.count(), 0);
        assert_never_opened(&s, id);

        // The same with the deletion noticed by a look at the stems dir first.
        let dir = s.create_song_folder(id).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        s.rescan_songs();
        assert!(s.save_key(id, "A minor", 0.3, 0.0).is_err());
        assert!(!dir.exists());

        // A separation that was writing its stems when the folder went: its files are gone
        // with it, and it is not recorded.
        let stems = s.separation_dir(id, "htdemucs").unwrap();
        std::fs::remove_dir_all(stems.parent().unwrap()).unwrap();
        let rows = [("drums".to_string(), stems.join("drums.flac"))];
        assert!(s.save_separation(id, "htdemucs", &rows).is_err());
        assert_never_opened(&s, id);

        // What the user does to the song afterwards starts a new folder, with that alone.
        s.insert_section(id, "Mine", 0.0, 5.0, 0).unwrap();
        assert_eq!(s.sections(id).unwrap().len(), 1);
        assert!(s.analysis(id).unwrap().is_none());
        // And an edit of something that went with the folder is refused once, not applied.
        let section = s.sections(id).unwrap()[0].clone();
        std::fs::remove_dir_all(s.song_folder(id).unwrap().unwrap()).unwrap();
        assert!(s.update_section(&section).is_err());
        assert!(s.put_chord(id, None, 0.0, 1.0, "C").is_ok(), "a new start");
        assert!(s.sections(id).unwrap().is_empty());
    }

    #[test]
    fn deleting_one_models_folder_removes_that_separation_only() {
        let (s, id) = one_song();
        fill(&s, id); // htdemucs, with data
        let six = separate(&s, id, "htdemucs_6s", &["drums", "guitar"]);
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs_6s", "htdemucs"]);
        std::fs::remove_dir_all(&six).unwrap();
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs"]);
        assert!(s.separation(id, Some("htdemucs_6s")).unwrap().is_none());
        assert_eq!(
            s.separation_for_track(id).unwrap().unwrap().model,
            "htdemucs"
        );
        assert!(s.rescan_songs(), "the library list hears of it");
        assert!(
            s.take_reset_songs().unwrap().is_empty(),
            "the song was not reset"
        );
        // The other separation keeps its mix, and the song its data.
        assert!(s.separation_for_track(id).unwrap().unwrap().stems[1].muted);
        assert_eq!(s.sections(id).unwrap().len(), 1);
        assert_eq!(s.analysis(id).unwrap().unwrap().key, "A minor");
        assert_eq!(s.notes(id).unwrap().len(), 1);

        // A separation with a stem file missing does not count as one.
        let dir = s.song_folder(id).unwrap().unwrap();
        std::fs::remove_file(dir.join("htdemucs/bass.flac")).unwrap();
        assert!(s.separation_for_track(id).unwrap().is_none());
        // The last one gone: a song without stems that still has its data.
        std::fs::remove_dir_all(dir.join("htdemucs")).unwrap();
        s.rescan_songs();
        assert!(!s.track(id).unwrap().unwrap().separated);
        assert_eq!(s.chords(id).unwrap().len(), 1);
        assert!(s.has_tempo_map(id).unwrap());
    }

    #[test]
    fn disk_usage_and_removing_what_takes_the_room() {
        let (s, id) = one_song();
        fill(&s, id); // htdemucs, with data
        separate(&s, id, "htdemucs_6s", &["drums", "guitar"]);
        let usage = s.disk_usage().unwrap();
        assert_eq!(usage.len(), 1);
        let song = &usage[0];
        assert_eq!(song.track_id, Some(id));
        let models: Vec<&str> = song.separations.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(models, ["htdemucs", "htdemucs_6s"]);
        assert!(song.stems_bytes() > 0 && song.data_bytes > 0);
        assert_eq!(song.bytes(), dir_size(&song.folder));

        // One separation goes; the other and the song's data stay.
        s.remove_separation(id, "htdemucs_6s").unwrap();
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs"]);
        // A name that is not a separation of the song deletes nothing.
        s.remove_separation(id, "..").unwrap();
        s.remove_separation(id, "nothing").unwrap();
        assert!(song.folder.join("song.json").is_file());
        s.remove_stems(id).unwrap();
        assert!(!s.track(id).unwrap().unwrap().separated);
        assert_eq!(s.sections(id).unwrap().len(), 1);
        assert_eq!(s.disk_usage().unwrap()[0].stems_bytes(), 0);

        // A song that left the library still has its folder, until that is removed.
        s.mark_missing_outside(&[]).unwrap();
        let usage = s.disk_usage().unwrap();
        assert_eq!(usage[0].track_id, None);
        assert!(s.remove_song_folder(&usage[0].folder.join("..")).is_err());
        s.remove_song_folder(&usage[0].folder).unwrap();
        assert!(!usage[0].folder.exists());
        assert!(s.disk_usage().unwrap().is_empty());
    }

    #[test]
    fn only_changes_from_outside_count_as_changes() {
        let (s, id) = one_song();
        fill(&s, id);
        let generation = s.songs_generation();
        assert!(!s.rescan_songs(), "the store's own writes are known to it");
        s.insert_section(id, "Verse", 10.0, 20.0, 1).unwrap();
        s.save_key(id, "C major", 0.4, 0.0).unwrap();
        assert!(!s.rescan_songs());
        assert_eq!(s.songs_generation(), generation);

        // Someone edits the song file by hand.
        let path = s.song_folder(id).unwrap().unwrap().join("song.json");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("\"Verse\"", "\"Strophe\"")).unwrap();
        assert!(s.rescan_songs());
        assert_ne!(s.songs_generation(), generation);
        assert_eq!(s.sections(id).unwrap()[1].name, "Strophe");
        assert!(s.take_reset_songs().unwrap().is_empty());
    }

    #[test]
    fn steps_that_finish_at_the_same_time_all_land() {
        let (s, id) = one_song();
        s.create_song_folder(id).unwrap();
        let s = std::sync::Arc::new(s);
        let threads: Vec<_> = (0..8u8)
            .map(|i| {
                let s = s.clone();
                std::thread::spawn(move || {
                    for round in 0..5 {
                        s.save_stem_notes(id, &format!("stem{i}"), &[note("", 40 + i)])
                            .unwrap();
                        s.insert_section(id, &format!("{i}.{round}"), 0.0, 1.0, 0)
                            .unwrap();
                        s.rescan_songs();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(s.notes(id).unwrap().len(), 8);
        let sections = s.sections(id).unwrap();
        assert_eq!(sections.len(), 40);
        let mut ids: Vec<i64> = sections.iter().map(|x| x.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 40);
        assert!(s.take_reset_songs().unwrap().is_empty());
    }

    #[test]
    fn tempo_map_and_sections_roundtrip() {
        let (s, id) = one_song();
        assert_eq!(s.load_tempo_map(id).unwrap(), TempoMap::default());
        assert!(!s.has_tempo_map(id).unwrap());
        let mut map = TempoMap::new(0.42, 93.5, 3, 4);
        map.set_tempo(16, 140.0);
        map.set_signature(8, 7, 8);
        s.save_tempo_map(id, &map).unwrap();
        assert_eq!(s.load_tempo_map(id).unwrap(), map);
        assert!(s.has_tempo_map(id).unwrap());

        let mut sec = s.insert_section(id, "Verse", 10.0, 20.0, 1).unwrap();
        s.insert_section(id, "Intro", 0.0, 10.0, 0).unwrap();
        sec.name = "Verse 1".into();
        s.update_section(&sec).unwrap();
        let list = s.sections(id).unwrap();
        assert_eq!(
            list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["Intro", "Verse 1"]
        );
        s.delete_section(id, sec.id).unwrap();
        assert_eq!(s.sections(id).unwrap().len(), 1);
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

    #[test]
    fn the_users_chords_cut_into_what_lies_under_them() {
        let (s, id) = one_song();
        s.create_song_folder(id).unwrap();
        s.save_chords(id, &detected_chords(&["C", "F", "G"]))
            .unwrap(); // 0–2, 2–4, 4–6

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
        // Every chord can be told from the others, and from the sections.
        let section = s.insert_section(id, "Intro", 0.0, 1.0, 0).unwrap();
        let mut ids: Vec<i64> = s.chords(id).unwrap().iter().map(|c| c.id).collect();
        ids.push(section.id);
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 6);
        s.delete_chord(id, am).unwrap();
        assert_eq!(chord_list(&s, id).len(), 4);
    }

    #[test]
    fn the_original_is_muted_once_there_are_stems_unless_set_by_hand() {
        use song_files::OriginalMix;
        let mut mix = OriginalMix::default();
        // Left alone: heard while it is all there is, muted next to stems.
        assert!(!mix.is_muted(false));
        assert!(mix.is_muted(true));
        // Unmuted by hand next to the stems: it stays so.
        mix.set_muted(false, true);
        assert_eq!(mix.muted, Some(false));
        assert!(!mix.is_muted(true) && !mix.is_muted(false));
        // Muted again: that is what the rule says, so nothing is kept, and the original
        // is heard again should the stems be deleted.
        mix.set_muted(true, true);
        assert_eq!(mix, OriginalMix::default());
        assert!(!mix.is_muted(false));
        // Muted by hand before there were stems: muted either way, until unmuted.
        mix.set_muted(true, false);
        assert!(mix.is_muted(false) && mix.is_muted(true));
        mix.set_muted(false, false);
        assert_eq!(mix, OriginalMix::default());

        // It is kept per song in `song.json`, and only what differs from the rule.
        let dir = std::env::temp_dir().join(format!("stem-original-mix-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.db");
        let stems = [LibraryFolder {
            path: "/m".into(),
            stems_dir: Some(dir.join("stems")),
        }];
        let s = Store::open(&db, &stems).unwrap();
        let a = s.upsert_track(&track("/m/a.mp3", "Song A", "X")).unwrap();
        let b = s.upsert_track(&track("/m/b.mp3", "Song B", "X")).unwrap();
        assert_eq!(s.original_mix(a).unwrap(), OriginalMix::default());
        s.save_original_mix(a, OriginalMix::default()).unwrap();
        assert_eq!(
            s.song_folder(a).unwrap(),
            None,
            "that alone makes no folder"
        );
        assert_eq!(s.original_peaks_cache(a).unwrap(), None);
        let by_hand = OriginalMix {
            gain_db: -6.0,
            muted: Some(false),
        };
        s.save_original_mix(a, by_hand).unwrap();
        drop(s);
        let s = Store::open(&db, &stems).unwrap();
        assert_eq!(s.original_mix(a).unwrap(), by_hand);
        assert_eq!(s.original_mix(b).unwrap(), OriginalMix::default());
        let folder = s.song_folder(a).unwrap().unwrap();
        assert_eq!(
            s.original_peaks_cache(a).unwrap(),
            Some(folder.join("original.peaks"))
        );
        let file = folder.join(song_files::SONG_FILE);
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(json["original"]["gain_db"], -6.0);
        assert_eq!(json["original"]["muted"], false);
        s.save_original_mix(a, OriginalMix::default()).unwrap();
        assert!(!std::fs::read_to_string(&file).unwrap().contains("original"));
        drop(s);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn speed_and_pitch_are_remembered_per_song() {
        use song_files::Practice;
        let dir = std::env::temp_dir().join(format!("stem-practice-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.db");
        let stems = [LibraryFolder {
            path: "/m".into(),
            stems_dir: Some(dir.join("stems")),
        }];
        let slow = Practice {
            speed_percent: 70,
            pitch_semitones: -2,
        };
        let (a, b) = {
            let s = Store::open(&db, &stems).unwrap();
            let a = s.upsert_track(&track("/m/a.mp3", "Song A", "X")).unwrap();
            let b = s.upsert_track(&track("/m/b.mp3", "Song B", "X")).unwrap();
            // Never played otherwise: as recorded, and that alone makes no folder.
            assert_eq!(s.practice(a).unwrap(), Practice::default());
            s.save_practice(a, Practice::default()).unwrap();
            assert_eq!(s.song_folder(a).unwrap(), None);
            s.save_practice(a, slow).unwrap();
            assert_eq!(s.practice(a).unwrap(), slow);
            // Each song has its own.
            assert_eq!(s.practice(b).unwrap(), Practice::default());
            (a, b)
        };
        // After a restart of the app.
        let s = Store::open(&db, &stems).unwrap();
        assert_eq!(s.practice(a).unwrap(), slow);
        assert_eq!(s.practice(b).unwrap(), Practice::default());
        // It is in the song's file, next to what else is known of the song, and leaves
        // that alone.
        let file = s
            .song_folder(a)
            .unwrap()
            .unwrap()
            .join(song_files::SONG_FILE);
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(json["practice"]["speed_percent"], 70);
        assert_eq!(json["practice"]["pitch_semitones"], -2);
        s.put_chord(a, None, 0.0, 1.0, "C").unwrap();
        assert_eq!(s.practice(a).unwrap(), slow);
        // Back to the recorded speed and pitch: nothing is left in the file.
        s.save_practice(a, Practice::default()).unwrap();
        assert_eq!(s.practice(a).unwrap(), Practice::default());
        assert!(!std::fs::read_to_string(&file).unwrap().contains("practice"));
        assert_eq!(s.chords(a).unwrap().len(), 1);
        drop(s);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn saving_chords_replaces_all_of_them_whoever_made_them() {
        let (s, id) = one_song();
        s.create_song_folder(id).unwrap();
        let labels = |s: &Store| -> Vec<String> {
            s.chords(id).unwrap().into_iter().map(|c| c.label).collect()
        };
        s.save_chords(id, &detected_chords(&["C", "F", "G"]))
            .unwrap();
        // The user's chords are chords like any other ...
        s.put_chord(id, None, 1.0, 3.0, "Am").unwrap();
        s.put_chord(id, None, 4.0, 6.0, NO_CHORD).unwrap();
        assert_eq!(labels(&s), ["C", "Am", "F", NO_CHORD]);
        // ... and saving a new set takes all of them and leaves exactly the new ones.
        s.save_chords(id, &detected_chords(&["D", "E"])).unwrap();
        assert_eq!(labels(&s), ["D", "E"]);
    }

    #[test]
    fn replacing_sections_replaces_all_of_them_whoever_made_them() {
        let (s, id) = one_song();
        s.create_song_folder(id).unwrap();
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

    #[test]
    fn a_new_database_has_only_the_library_listing() {
        let s = Store::open_in_memory().unwrap();
        let conn = s.conn.lock();
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                 AND name NOT LIKE 'tracks_fts_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(tables, ["tracks", "tracks_fts"]);
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
    }

    #[test]
    fn a_database_of_version_4_gets_the_new_columns_and_is_read_again() {
        let dir = std::env::temp_dir().join(format!("stem-v4-db-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.db");
        {
            // The layout of version 4, with a track in it.
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (
                     id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE,
                     file_size INTEGER NOT NULL DEFAULT 0, mtime INTEGER NOT NULL DEFAULT 0,
                     content_hash TEXT, title TEXT NOT NULL DEFAULT '',
                     artist TEXT NOT NULL DEFAULT '', album TEXT NOT NULL DEFAULT '',
                     duration_s REAL NOT NULL DEFAULT 0, sample_rate INTEGER NOT NULL DEFAULT 0,
                     channels INTEGER NOT NULL DEFAULT 0,
                     added_at INTEGER NOT NULL DEFAULT (unixepoch()),
                     missing INTEGER NOT NULL DEFAULT 0);
                 CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album, tokenize = 'unicode61 remove_diacritics 2');
                 INSERT INTO tracks (id, path, file_size, mtime, title, artist)
                     VALUES (7, '/music/old.mp3', 10, 1234, 'Old Song', 'Someone');
                 INSERT INTO tracks_fts (rowid, title, artist, album) VALUES (7, 'Old Song', 'Someone', '');
                 PRAGMA user_version = 4;",
            )
            .unwrap();
        }
        let s = Store::open(&db, &[]).unwrap();
        assert_eq!(Store::version(&s.conn.lock()).unwrap(), VERSION);
        // The track is still there and found, with nothing in the new fields yet.
        let found = s.search_tracks("old").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].id, found[0].year, found[0].cover.clone()),
            (7, 0, None)
        );
        // Its size is kept and its time is not, so the next scan reads its tags again.
        assert_eq!(
            s.track_fingerprint(Path::new("/music/old.mp3")).unwrap(),
            Some((10, 0))
        );
        drop(s);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn tracks_are_listed_in_the_order_asked_for() {
        let s = Store::open_in_memory().unwrap();
        let add = |path: &str, title: &str, artist: &str, album: &str, album_artist: &str, no| {
            s.upsert_track(&NewTrack {
                path: path.into(),
                title: title.into(),
                artist: artist.into(),
                album: album.into(),
                album_artist: album_artist.into(),
                track_no: no,
                genre: "Rock".into(),
                ..Default::default()
            })
            .unwrap()
        };
        add("/m/1", "Zebra", "Beta", "Second", "", 2);
        add("/m/2", "Apple", "Beta", "Second", "", 1);
        add("/m/3", "Mango", "alpha", "First", "", 0);
        add("/m/4", "Loose", "", "", "", 0);
        // On a compilation the album's artist decides where the song is listed.
        add("/m/5", "Guest", "Zed", "First", "Alpha", 3);
        let titles = |order| -> Vec<String> {
            s.search_tracks_by("", order)
                .unwrap()
                .into_iter()
                .map(|t| t.title)
                .collect()
        };
        assert_eq!(
            titles(TrackOrder::Title),
            ["Apple", "Guest", "Loose", "Mango", "Zebra"]
        );
        // Albums in track order; what has no artist or album comes last.
        assert_eq!(
            titles(TrackOrder::Artist),
            ["Mango", "Guest", "Apple", "Zebra", "Loose"]
        );
        assert_eq!(
            titles(TrackOrder::Album),
            ["Mango", "Guest", "Apple", "Zebra", "Loose"]
        );
        assert_eq!(
            titles(TrackOrder::Added),
            ["Guest", "Loose", "Mango", "Apple", "Zebra"]
        );
        // Found by album artist and by genre too.
        assert_eq!(s.search_tracks("alpha").unwrap().len(), 2);
        assert_eq!(s.search_tracks("rock").unwrap().len(), 5);
        assert_eq!(TrackOrder::from_key("album"), TrackOrder::Album);
        assert_eq!(TrackOrder::from_key("nonsense"), TrackOrder::Artist);
    }

    #[test]
    fn a_database_from_before_the_migrations_is_set_aside() {
        let dir = std::env::temp_dir().join(format!("stem-old-db-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (id INTEGER PRIMARY KEY, old_column TEXT);
                 INSERT INTO tracks (old_column) VALUES ('x');
                 PRAGMA user_version = 3;",
            )
            .unwrap();
        }
        for _ in 0..2 {
            let s = Store::open(&db, &[]).unwrap();
            assert!(s.search_tracks("").unwrap().is_empty());
            assert_eq!(Store::version(&s.conn.lock()).unwrap(), VERSION);
        }
        // The old file is kept, untouched, under a name that says which version it is.
        let old = Connection::open(dir.join("library.v3.db")).unwrap();
        let rows: i64 = old
            .query_row("SELECT count(*) FROM tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        drop(old);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_database_of_a_newer_version_is_refused() {
        let dir = std::env::temp_dir().join(format!("stem-new-db-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("library.db");
        Connection::open(&db)
            .unwrap()
            .pragma_update(None, "user_version", VERSION + 1)
            .unwrap();
        let error = Store::open(&db, &[]).err().unwrap();
        assert!(format!("{error:#}").contains("newer version"));
        // Nothing was changed or moved.
        assert!(db.is_file());
        std::fs::remove_dir_all(dir).ok();
    }
}
