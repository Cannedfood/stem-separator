//! SQLite-backed library.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

use crate::tempo::{SignatureEvent, TempoEvent, TempoMap};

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
        Ok(Self { conn: Mutex::new(conn) })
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
            .query_row(&format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.id = ?1"), [id], track_from_row)
            .optional()?)
    }

    pub fn track_count(&self) -> Result<u64> {
        Ok(self.conn.lock().query_row("SELECT count(*) FROM tracks WHERE missing = 0", [], |r| r.get::<_, i64>(0))? as u64)
    }

    /// Lists tracks matching `query` (prefix match on every word over title, artist and album);
    /// an empty query lists everything.
    pub fn search_tracks(&self, query: &str) -> Result<Vec<Track>> {
        let conn = self.conn.lock();
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>())
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\"*"))
            .collect();
        let order = "ORDER BY t.artist COLLATE NOCASE, t.album COLLATE NOCASE, t.title COLLATE NOCASE";
        let rows = if terms.is_empty() {
            let mut stmt = conn.prepare(&format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.missing = 0 {order}"))?;
            stmt.query_map([], track_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t JOIN tracks_fts f ON f.rowid = t.id
                 WHERE tracks_fts MATCH ?1 AND t.missing = 0 {order}"
            ))?;
            stmt.query_map([terms.join(" ")], track_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    /// Marks tracks below `folder` that are not in `seen` as missing. Returns how many.
    pub fn mark_missing_except(&self, folder: &Path, seen: &std::collections::HashSet<PathBuf>) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut count = 0;
        {
            let mut stmt = tx.prepare("SELECT id, path FROM tracks WHERE missing = 0")?;
            let rows: Vec<(i64, String)> =
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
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
            let rows: Vec<(i64, String)> =
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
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
    pub fn save_separation(&self, track_id: i64, model: &str, stems: &[(String, PathBuf)]) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM separations WHERE track_id = ?1 AND model = ?2", params![track_id, model])?;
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

    /// The most recent finished separation of a track.
    pub fn separation_for_track(&self, track_id: i64) -> Result<Option<Separation>> {
        self.separation(track_id, None)
    }

    /// Models a track has finished separations for, most recent first.
    pub fn separated_models(&self, track_id: i64) -> Result<Vec<String>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT model FROM separations WHERE track_id = ?1 AND status = 'done' ORDER BY id DESC")?;
        let rows = stmt.query_map([track_id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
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
        let Some((id, model)) = head else { return Ok(None) };
        let mut stmt = conn.prepare(
            "SELECT id, name, path, gain_db, muted, soloed FROM stems WHERE separation_id = ?1 ORDER BY sort_order",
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
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(Separation { id, track_id, model, stems }))
    }

    pub fn update_stem_mix(&self, stem_id: i64, gain_db: f64, muted: bool, soloed: bool) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE stems SET gain_db = ?2, muted = ?3, soloed = ?4 WHERE id = ?1",
            params![stem_id, gain_db, muted, soloed],
        )?;
        Ok(())
    }

    // ---- tempo map ------------------------------------------------------------------------

    pub fn load_tempo_map(&self, track_id: i64) -> Result<TempoMap> {
        let conn = self.conn.lock();
        let anchor: f64 = conn
            .query_row("SELECT first_downbeat_s FROM grid_anchor WHERE track_id = ?1", [track_id], |r| r.get(0))
            .optional()?
            .unwrap_or(0.0);
        let mut stmt = conn.prepare("SELECT bar, bpm FROM tempo_events WHERE track_id = ?1 ORDER BY bar")?;
        let tempos = stmt
            .query_map([track_id], |r| Ok(TempoEvent { bar: r.get(0)?, bpm: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt =
            conn.prepare("SELECT bar, numerator, denominator FROM signature_events WHERE track_id = ?1 ORDER BY bar")?;
        let signatures = stmt
            .query_map([track_id], |r| Ok(SignatureEvent { bar: r.get(0)?, numerator: r.get(1)?, denominator: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(TempoMap::from_events(anchor, tempos, signatures))
    }

    pub fn save_tempo_map(&self, track_id: i64, map: &TempoMap) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM tempo_events WHERE track_id = ?1", [track_id])?;
        tx.execute("DELETE FROM signature_events WHERE track_id = ?1", [track_id])?;
        for e in map.tempos() {
            tx.execute("INSERT INTO tempo_events (track_id, bar, bpm) VALUES (?1, ?2, ?3)", params![track_id, e.bar, e.bpm])?;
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

    pub fn insert_section(&self, track_id: i64, name: &str, start_s: f64, end_s: f64, color: u32) -> Result<Section> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO sections (track_id, name, start_s, end_s, color) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![track_id, name, start_s, end_s, color],
        )?;
        Ok(Section { id: conn.last_insert_rowid(), track_id, name: name.to_string(), start_s, end_s, color })
    }

    pub fn update_section(&self, s: &Section) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE sections SET name = ?2, start_s = ?3, end_s = ?4, color = ?5 WHERE id = ?1",
            params![s.id, s.name, s.start_s, s.end_s, s.color],
        )?;
        Ok(())
    }

    pub fn delete_section(&self, id: i64) -> Result<()> {
        self.conn.lock().execute("DELETE FROM sections WHERE id = ?1", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, title: &str, artist: &str) -> NewTrack {
        NewTrack { path: path.into(), title: title.into(), artist: artist.into(), duration_s: 180.0, ..Default::default() }
    }

    #[test]
    fn upsert_and_search() {
        let s = Store::open_in_memory().unwrap();
        let a = s.upsert_track(&track("/m/a.mp3", "Blue Monday", "New Order")).unwrap();
        let b = s.upsert_track(&track("/m/b.mp3", "Monday Morning", "Fleetwood Mac")).unwrap();
        assert_ne!(a, b);
        assert_eq!(s.search_tracks("").unwrap().len(), 2);
        assert_eq!(s.search_tracks("mond").unwrap().len(), 2);
        assert_eq!(s.search_tracks("mond order").unwrap().len(), 1);
        assert_eq!(s.search_tracks("fleet").unwrap()[0].id, b);
        assert!(s.search_tracks("\"(*").unwrap().len() == 2); // punctuation only = empty query

        // re-scan with changed tags keeps the id and updates the index
        let a2 = s.upsert_track(&track("/m/a.mp3", "Temptation", "New Order")).unwrap();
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
        let stems = vec![("drums".to_string(), PathBuf::from("/s/drums.flac")), ("bass".to_string(), PathBuf::from("/s/bass.flac"))];
        s.save_separation(id, "htdemucs", &stems).unwrap();
        s.save_separation(id, "htdemucs", &stems).unwrap(); // replaces
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs"]);
        s.save_separation(id, "htdemucs_6s", &stems[..1]).unwrap();
        assert_eq!(s.separated_models(id).unwrap(), ["htdemucs_6s", "htdemucs"]);
        assert_eq!(s.separation(id, None).unwrap().unwrap().model, "htdemucs_6s");
        assert_eq!(s.separation(id, Some("htdemucs")).unwrap().unwrap().stems.len(), 2);
        assert!(s.separation(id, Some("htdemucs_ft")).unwrap().is_none());
        s.save_separation(id, "htdemucs", &stems).unwrap(); // most recent again
        let sep = s.separation_for_track(id).unwrap().unwrap();
        assert_eq!(sep.stems.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["drums", "bass"]);
        s.update_stem_mix(sep.stems[1].id, -6.0, true, false).unwrap();
        let sep = s.separation_for_track(id).unwrap().unwrap();
        assert_eq!((sep.stems[1].gain_db, sep.stems[1].muted, sep.stems[1].soloed), (-6.0, true, false));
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
        assert_eq!(list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Intro", "Verse 1"]);
        s.delete_section(sec.id).unwrap();
        assert_eq!(s.sections(id).unwrap().len(), 1);
    }
}
