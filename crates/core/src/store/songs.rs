//! The song folders in the stems dirs, and everything the store reads from and writes to them.
//!
//! Every library folder has a stems dir (`<library folder>/stems` unless the settings name
//! another), whose content mirrors the folders of the library folder: the song folder of
//! `<library folder>/Album/Song.mp3` is made at `<stems dir>/Album/Song.mp3.stems`. The
//! stems dir may be the library folder itself; the song folder is then next to the music
//! file.
//!
//! Which folder is whose is remembered in memory only, from looking at the stems dirs: a
//! folder belongs to the song whose music file its `song.json` names, wherever it is and
//! whatever it is called. Every access checks
//! that the folder is still there, so a folder that was deleted (with the app closed or
//! running) is at once a song that was never opened.
//!
//! One lock covers the index and every file access, so the steps of an analysis that run
//! side by side do not overwrite each other's changes to `song.json`. Two programs writing
//! to the same song at the same moment are not protected from each other.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;

use super::song_files::{
    self, BEATS_FILE, BeatsFile, FORMAT, LYRICS_FILE, LyricsFile, NOTES_FILE, NotesFile,
    OriginalMix, Practice, SEPARATION_FILE, SONG_FILE, SeparationFile, SongFile, Source, StemFile,
    TempoFile,
};
use super::{
    Analysis, AutoSection, Beat, Check, Chord, DrumBeat, KeyChange, Note, Section, Separation,
    Stem, StemActivity, Store, Track, Word,
};
use crate::settings::LibraryFolder;
use crate::stem_layout::song_folder_name;
use crate::tempo::TempoMap;

/// Modification time and size of a `song.json`: changed means someone wrote to it.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file()
        .then(|| (meta.modified().unwrap_or(UNIX_EPOCH), meta.len()))
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    /// The song's folder.
    folder: PathBuf,
    /// The models it has a separation of, by name.
    models: Vec<String>,
    stamp: Stamp,
}

/// A song folder as a look at the stems dir found it.
struct Found {
    source: PathBuf,
    entry: Entry,
}

/// What the stems dirs were last seen to hold.
pub(super) struct Songs {
    /// The library folders, each with its stems dir.
    pub(super) folders: Vec<LibraryFolder>,
    /// Where the folders of songs outside every library folder are made: only a store
    /// that is gone when it is dropped has one, and it is removed with the store.
    pub(super) temporary: Option<PathBuf>,
    /// Music file → its folder.
    entries: HashMap<PathBuf, Entry>,
    /// Folders this store wrote to while a look at the stems dir was under way: what that
    /// look saw of them may be out of date.
    touched: HashSet<PathBuf>,
    /// Music files whose folder was found deleted, until someone asks ([`Store::take_reset_songs`]).
    reset: Vec<PathBuf>,
}

impl Drop for Songs {
    fn drop(&mut self) {
        if let Some(root) = &self.temporary {
            std::fs::remove_dir_all(root).ok();
        }
    }
}

/// Whether a song has a folder.
enum Lookup {
    Found(PathBuf),
    /// It had one the last time anyone looked, and it is gone now.
    Deleted,
    None,
}

/// What a write does for a song without a folder.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Makes the folder: something the user does to a song, or the start of work on it.
    Create,
    /// Fails: results of work that was started when the folder was there. A folder that was
    /// deleted meanwhile is not brought back by a task that was still running.
    Existing,
}

/// Only the part of `song.json` that says whose folder it is.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    source: HeaderSource,
}

#[derive(Default, Deserialize)]
struct HeaderSource {
    #[serde(default)]
    path: String,
}

/// The models a song folder has a separation of.
fn models_in(dir: &Path) -> Vec<String> {
    let mut models: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join(SEPARATION_FILE).is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    models.sort();
    models
}

/// Looks at every folder below the stems dirs `roots`, however deep, for song folders.
/// `known` says whose a folder was the last time, which saves reading a `song.json` that
/// has not changed.
fn scan(roots: &[PathBuf], known: &HashMap<PathBuf, (Stamp, PathBuf)>) -> Vec<Found> {
    let mut found = Vec::new();
    let mut seen_folders = HashSet::new();
    for root in roots {
        let mut walk = walkdir::WalkDir::new(root).into_iter();
        while let Some(entry) = walk.next() {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_dir() {
                continue;
            }
            let file = entry.path().join(SONG_FILE);
            let stamp = stamp(&file);
            if stamp.is_none() {
                continue;
            }
            // Nothing below a song folder is another song's.
            walk.skip_current_dir();
            let folder = entry.into_path();
            // One stems dir inside another: seen once.
            if !seen_folders.insert(folder.clone()) {
                continue;
            }
            let source = match known.get(&folder) {
                Some((seen, source)) if *seen == stamp => source.clone(),
                // A file that cannot be read says nothing: the folder is nobody's.
                _ => match song_files::read::<Header>(&file) {
                    Ok(Some(h)) if !h.source.path.is_empty() => PathBuf::from(h.source.path),
                    _ => continue,
                },
            };
            let models = models_in(&folder);
            found.push(Found {
                source,
                entry: Entry {
                    folder,
                    models,
                    stamp,
                },
            });
        }
    }
    // Two folders that name the same music file: the first by path is the song's.
    found.sort_by(|a, b| a.entry.folder.cmp(&b.entry.folder));
    found
}

/// Removes the folders from `dir` upwards that are empty, as far as below `root`: what a
/// song folder that was moved or deleted leaves behind.
fn remove_empty_folders(mut dir: &Path, root: &Path) {
    while dir != root && dir.starts_with(root) && std::fs::remove_dir(dir).is_ok() {
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break,
        }
    }
}

/// A name is free for a new folder if nothing is there, or only an empty folder.
fn is_free(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => !path.exists(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Songs {
    pub(super) fn new(folders: Vec<LibraryFolder>, temporary: Option<PathBuf>) -> Self {
        Self {
            folders,
            temporary,
            entries: HashMap::new(),
            touched: HashSet::new(),
            reset: Vec::new(),
        }
    }

    /// The stems dirs, each once.
    pub(super) fn roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self.folders.iter().map(|f| f.stems_dir()).collect();
        roots.extend(self.temporary.clone());
        roots.sort();
        roots.dedup();
        roots
    }

    /// The stems dir a song's folder belongs in and the place of its music file in the
    /// library folder: the library folder the file is in (the innermost, if one is inside
    /// another). `None` for a file outside every library folder.
    fn home(&self, source: &Path) -> Option<(PathBuf, PathBuf)> {
        let library = self
            .folders
            .iter()
            .filter(|f| source.starts_with(&f.path))
            .max_by_key(|f| f.path.components().count());
        if let Some(library) = library {
            let rest = source.strip_prefix(&library.path).ok()?;
            return Some((library.stems_dir(), rest.to_path_buf()));
        }
        let root = self.temporary.clone()?;
        let rest = source
            .components()
            .filter(|c| matches!(c, std::path::Component::Normal(_)))
            .collect();
        Some((root, rest))
    }

    /// The stems dir a song folder is in and may be tidied up in: not one that is, or
    /// holds, a library folder, where every folder is the user's.
    fn tidy_root(&self, folder: &Path) -> Option<PathBuf> {
        self.roots().into_iter().find(|root| {
            folder.starts_with(root) && !self.folders.iter().any(|f| f.path.starts_with(root))
        })
    }

    pub(super) fn temporary() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "stem-store-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::remove_dir_all(&root).ok();
        Self::new(Vec::new(), Some(root))
    }

    /// What a store knows that was just opened, before its first look at the stems dir.
    #[cfg(test)]
    pub(super) fn forget_everything(&mut self) {
        self.entries.clear();
    }

    pub(super) fn has_stems(&self, source: &Path) -> bool {
        self.entries
            .get(source)
            .is_some_and(|e| !e.models.is_empty())
    }

    /// The folder of a song, after checking that it is still there.
    fn lookup(&mut self, source: &Path) -> Lookup {
        let Some(entry) = self.entries.get(source) else {
            return Lookup::None;
        };
        let dir = entry.folder.clone();
        if dir.join(SONG_FILE).is_file() {
            return Lookup::Found(dir);
        }
        self.entries.remove(source);
        self.reset.push(source.to_path_buf());
        Lookup::Deleted
    }

    /// Takes what a look at the stems dir found. True if it differs from what was known.
    fn apply(&mut self, found: Vec<Found>) -> bool {
        let mut entries: HashMap<PathBuf, Entry> = HashMap::new();
        for f in found {
            if !self.touched.contains(&f.entry.folder) {
                entries.entry(f.source).or_insert(f.entry);
            }
        }
        for (source, entry) in &self.entries {
            if self.touched.contains(&entry.folder) {
                entries.insert(source.clone(), entry.clone());
            } else if !entries.contains_key(source) {
                self.reset.push(source.clone());
            }
        }
        self.touched.clear();
        let changed = entries != self.entries;
        self.entries = entries;
        changed
    }

    /// A folder for the song of the music file `source`, where it belongs in the stems dir
    /// of its library folder, that no song has and nothing unknown is using. Names that
    /// differ only in letter case are the same folder on Windows and macOS. `None` for a
    /// file outside every library folder.
    fn free_dir(&self, source: &Path) -> Option<PathBuf> {
        let (root, rest) = self.home(source)?;
        let parent = match rest.parent() {
            Some(parent) => root.join(parent),
            None => root,
        };
        let file = rest.file_name()?.to_string_lossy().into_owned();
        let used: HashSet<String> = self
            .entries
            .values()
            .map(|e| e.folder.to_string_lossy().to_lowercase())
            .collect();
        (1..)
            .map(|n| parent.join(song_folder_name(&file, n)))
            .find(|dir| !used.contains(&dir.to_string_lossy().to_lowercase()) && is_free(dir))
    }

    /// Whether `folder` is where the song folder of `source` is made, or one of the names
    /// it gets there when that one is taken.
    fn is_at_home(&self, source: &Path, folder: &Path) -> bool {
        let Some((root, rest)) = self.home(source) else {
            return true;
        };
        let parent = match rest.parent() {
            Some(parent) => root.join(parent),
            None => root,
        };
        let file = rest.file_name().unwrap_or_default().to_string_lossy();
        folder.parent() == Some(&parent)
            && (1..10).any(|n| folder.file_name() == Some(song_folder_name(&file, n).as_ref()))
    }

    /// Moves the folder of a song to where it belongs now that its music file is
    /// `source`, so that the stems dir goes on mirroring the library folder. Returns where
    /// the folder is afterwards: where it was, if it could not be moved (another disk, no
    /// permission). It is the song's either way.
    fn move_home(&self, source: &Path, folder: &Path) -> PathBuf {
        if self.is_at_home(source, folder) {
            return folder.to_path_buf();
        }
        let Some(target) = self.free_dir(source) else {
            return folder.to_path_buf();
        };
        let moved = target
            .parent()
            .is_some_and(|parent| std::fs::create_dir_all(parent).is_ok())
            // An empty folder may be in the way; nothing else is (`free_dir`).
            && (std::fs::remove_dir(&target).is_ok() || !target.exists())
            && std::fs::rename(folder, &target).is_ok();
        if !moved {
            return folder.to_path_buf();
        }
        if let (Some(root), Some(parent)) = (self.tidy_root(folder), folder.parent()) {
            remove_empty_folders(parent, &root);
        }
        target
    }

    /// Makes the folder of a song that has none, with a `song.json` that says whose it is.
    fn create(&mut self, track: &Track) -> Result<PathBuf> {
        let dir = self.free_dir(&track.path).ok_or_else(|| {
            anyhow!(
                "'{}' is not in a library folder, so there is no stems folder for it",
                track.path.display()
            )
        })?;
        std::fs::create_dir_all(&dir)?;
        let mut source = source_of(track);
        if let Some((size, sha256)) = fingerprint(&track.path) {
            (source.size, source.sha256) = (size, sha256);
        }
        let song = SongFile {
            source,
            ..Default::default()
        };
        song_files::write(&dir.join(SONG_FILE), &song)?;
        self.adopt(&track.path, &dir);
        Ok(dir)
    }

    /// Records a folder this store made or wrote to as the song's.
    fn adopt(&mut self, source: &Path, folder: &Path) {
        self.entries.insert(
            source.to_path_buf(),
            Entry {
                folder: folder.to_path_buf(),
                models: models_in(folder),
                stamp: stamp(&folder.join(SONG_FILE)),
            },
        );
        self.touched.insert(folder.to_path_buf());
    }

    /// After a write to a song's folder: what is known of it is what is there now.
    fn wrote(&mut self, source: &Path) {
        if let Some(folder) = self.entries.get(source).map(|e| e.folder.clone()) {
            self.adopt(source, &folder);
        }
    }

    /// The folder a write goes to.
    fn dir_for_write(&mut self, track: &Track, mode: Mode) -> Result<PathBuf> {
        match self.lookup(&track.path) {
            Lookup::Found(dir) => Ok(dir),
            Lookup::Deleted => Err(anyhow!("the song folder of '{}' was deleted", track.title)),
            Lookup::None if mode == Mode::Create => self.create(track),
            Lookup::None => Err(anyhow!(
                "'{}' has no song folder (it was deleted, or the song was never opened)",
                track.title
            )),
        }
    }
}

fn source_of(track: &Track) -> Source {
    Source {
        path: track.path.to_string_lossy().into_owned(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration_s: track.duration_s,
        size: 0,
        sha256: String::new(),
    }
}

/// Size and SHA-256 of a music file: what a song folder remembers of its file, to find it
/// again after it was moved or renamed. `None` if the file cannot be read.
fn fingerprint(path: &Path) -> Option<(u64, String)> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    Some((size, hex::encode(hasher.finalize())))
}

/// The separations in a song folder whose stem files are all there, the latest first.
fn separations(dir: &Path) -> Vec<SeparationFile> {
    let mut list: Vec<SeparationFile> = models_in(dir)
        .into_iter()
        .filter_map(|model| {
            let folder = dir.join(&model);
            let file: SeparationFile = song_files::read(&folder.join(SEPARATION_FILE)).ok()??;
            let complete =
                !file.stems.is_empty() && file.stems.iter().all(|s| folder.join(&s.file).is_file());
            // The folder name is what the model is called, whatever the file says.
            complete.then_some(SeparationFile { model, ..file })
        })
        .collect();
    list.sort_by(|a, b| {
        (b.separated_at_unix_ms, &b.model).cmp(&(a.separated_at_unix_ms, &a.model))
    });
    list
}

fn separation_of(track_id: i64, dir: &Path, file: SeparationFile) -> Separation {
    let folder = dir.join(&file.model);
    Separation {
        track_id,
        model: file.model,
        stems: file
            .stems
            .into_iter()
            .map(|s| Stem {
                path: folder.join(&s.file),
                name: s.name,
                gain_db: s.gain_db,
                muted: s.muted,
                soloed: s.soloed,
                view: s.view,
                show_lyrics: s.show_lyrics,
            })
            .collect(),
    }
}

/// What one song folder takes on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct SongUsage {
    pub folder: PathBuf,
    /// "Artist - Title" as `song.json` has it; the name of the folder if it has no tags.
    pub title: String,
    /// The song in the library; `None` if its music file is not in the library any more
    /// (deleted, moved out of the library folders, or changed beyond recognition).
    pub track_id: Option<i64>,
    /// Its separations, each with the size of its folder in bytes.
    pub separations: Vec<(String, u64)>,
    /// Everything else in the folder: what is known about the song.
    pub data_bytes: u64,
}

impl SongUsage {
    pub fn stems_bytes(&self) -> u64 {
        self.separations.iter().map(|(_, bytes)| bytes).sum()
    }

    pub fn bytes(&self) -> u64 {
        self.stems_bytes() + self.data_bytes
    }
}

/// The size of everything below `dir`, in bytes.
pub fn dir_size(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

impl Store {
    // ---- disk usage -----------------------------------------------------------------------

    /// What every song folder takes on disk, the largest first. Reads the whole stems dir:
    /// not for the UI thread.
    #[profiling::function]
    pub fn disk_usage(&self) -> Result<Vec<SongUsage>> {
        self.rescan_songs();
        let entries: Vec<(PathBuf, Entry)> = {
            let songs = self.songs.lock();
            songs
                .entries
                .iter()
                .map(|(source, e)| (source.clone(), e.clone()))
                .collect()
        };
        let mut usage = Vec::new();
        for (source, entry) in entries {
            let folder = entry.folder.clone();
            let track_id: Option<i64> =
                rusqlite::OptionalExtension::optional(self.conn.lock().query_row(
                    "SELECT id FROM tracks WHERE path = ?1 AND missing = 0",
                    [source.to_string_lossy()],
                    |r| r.get(0),
                ))?;
            let title = match song_files::read::<SongFile>(&folder.join(SONG_FILE)) {
                Ok(Some(song)) if !song.source.title.is_empty() => {
                    if song.source.artist.is_empty() {
                        song.source.title
                    } else {
                        format!("{} - {}", song.source.artist, song.source.title)
                    }
                }
                _ => folder
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            };
            let separations: Vec<(String, u64)> = entry
                .models
                .iter()
                .map(|model| (model.clone(), dir_size(&folder.join(model))))
                .collect();
            let total = dir_size(&folder);
            let stems: u64 = separations.iter().map(|(_, bytes)| bytes).sum();
            usage.push(SongUsage {
                folder,
                title,
                track_id,
                separations,
                data_bytes: total.saturating_sub(stems),
            });
        }
        usage.sort_by(|a, b| {
            b.bytes()
                .cmp(&a.bytes())
                .then_with(|| a.title.cmp(&b.title))
        });
        Ok(usage)
    }

    /// Deletes a song's separation with `model`: its stems and their mix. What is known
    /// about the song stays. Nothing happens if there is none.
    #[profiling::function]
    pub fn remove_separation(&self, track_id: i64, model: &str) -> Result<()> {
        let Some(track) = self.track_row(track_id)? else {
            return Ok(());
        };
        let mut songs = self.songs.lock();
        let Lookup::Found(dir) = self.lookup(&mut songs, &track.path) else {
            return Ok(());
        };
        // Only a separation's own folder, never something a name with a path in it points to.
        if !models_in(&dir).iter().any(|m| m == model) {
            return Ok(());
        }
        std::fs::remove_dir_all(dir.join(model))?;
        songs.wrote(&track.path);
        // Whoever shows the song or lists it looks again.
        self.songs_generation.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Deletes every separation of a song; what is known about the song stays.
    #[profiling::function]
    pub fn remove_stems(&self, track_id: i64) -> Result<()> {
        for model in self.separated_models(track_id)? {
            self.remove_separation(track_id, &model)?;
        }
        Ok(())
    }

    /// Deletes a song folder with everything in it: stems, analysis and what was edited by
    /// hand. For the folders of songs that are not in the library any more. Refuses
    /// anything that is not a song folder in a stems dir.
    #[profiling::function]
    pub fn remove_song_folder(&self, folder: &Path) -> Result<()> {
        let mut songs = self.songs.lock();
        let source = songs
            .entries
            .iter()
            .find(|(_, e)| e.folder == folder)
            .map(|(source, _)| source.clone());
        let Some(source) = source else {
            bail!("{} is not a song folder", folder.display());
        };
        std::fs::remove_dir_all(folder)?;
        if let (Some(root), Some(parent)) = (songs.tidy_root(folder), folder.parent()) {
            remove_empty_folders(parent, &root);
        }
        songs.entries.remove(&source);
        songs.reset.push(source);
        self.songs_generation.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    // ---- the folders ----------------------------------------------------------------------

    /// The stems dirs this store keeps the song folders in: one for each library folder,
    /// each once.
    pub fn stems_dirs(&self) -> Vec<PathBuf> {
        self.songs.lock().roots()
    }

    /// The library folders and where each keeps its song folders, as the settings have
    /// them now. The song folders are looked at again: those in a stems dir that is no
    /// longer one are songs that were never opened, and nothing is moved or deleted.
    #[profiling::function]
    pub fn set_library_folders(&self, folders: &[LibraryFolder]) {
        {
            let mut songs = self.songs.lock();
            if songs.folders == folders {
                return;
            }
            songs.folders = folders.to_vec();
        }
        self.rescan_songs();
    }

    /// Looks at the stems dirs again: folders that were deleted, added, renamed or edited by
    /// someone else since the last look. Reading the disk happens without holding up other
    /// users of the store. True if anything changed.
    #[profiling::function]
    pub fn rescan_songs(&self) -> bool {
        let (roots, known) = {
            let mut songs = self.songs.lock();
            songs.touched.clear();
            let known = songs
                .entries
                .iter()
                .map(|(source, e)| (e.folder.clone(), (e.stamp, source.clone())))
                .collect();
            (songs.roots(), known)
        };
        let found = scan(&roots, &known);
        let changed = self.songs.lock().apply(found);
        if changed {
            self.songs_generation.fetch_add(1, Ordering::Relaxed);
        }
        changed
    }

    /// Changes whenever the song folders were found changed from outside: by a look at the
    /// stems dir, or by an access that found a folder gone.
    pub fn songs_generation(&self) -> u64 {
        self.songs_generation.load(Ordering::Relaxed)
    }

    /// The songs whose folder was found deleted since this was last asked. They are songs
    /// that were never opened now; whoever holds work or state for them drops it.
    #[profiling::function]
    pub fn take_reset_songs(&self) -> Result<Vec<i64>> {
        let sources = std::mem::take(&mut self.songs.lock().reset);
        let conn = self.conn.lock();
        let mut ids = Vec::new();
        for source in sources {
            let id: Option<i64> = rusqlite::OptionalExtension::optional(conn.query_row(
                "SELECT id FROM tracks WHERE path = ?1",
                [source.to_string_lossy()],
                |r| r.get(0),
            ))?;
            ids.extend(id);
        }
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// Gives the folders of songs whose music file is gone to the file they belong to now:
    /// one of `candidates` (files the library has just seen for the first time) with the
    /// size and content the folder remembers. So a music file that was moved or renamed
    /// keeps its stems, its analysis and what was edited, and its folder moves to where the
    /// file is now in the library folder. Returns how many were found.
    ///
    /// The old place of the file is a song that was never opened from then on; if a file
    /// with other content appears there, it is a new song.
    #[profiling::function]
    pub fn reattach_moved(&self, candidates: &[PathBuf]) -> Result<usize> {
        // Folders whose file is gone, by the size of that file. Reading the disk happens
        // without holding up other users of the store.
        let entries: Vec<(PathBuf, PathBuf)> = {
            let songs = self.songs.lock();
            songs
                .entries
                .iter()
                .map(|(source, e)| (source.clone(), e.folder.clone()))
                .collect()
        };
        let has_folder: HashSet<&PathBuf> = entries.iter().map(|(source, _)| source).collect();
        let mut orphans: HashMap<u64, Vec<(PathBuf, PathBuf, String)>> = HashMap::new();
        for (source, folder) in &entries {
            if source.is_file() {
                continue;
            }
            let file = folder.join(SONG_FILE);
            let Ok(Some(song)) = song_files::read::<SongFile>(&file) else {
                continue;
            };
            if !song.source.sha256.is_empty() {
                orphans.entry(song.source.size).or_default().push((
                    source.clone(),
                    folder.clone(),
                    song.source.sha256,
                ));
            }
        }
        if orphans.is_empty() {
            return Ok(0);
        }
        let mut moves = Vec::new();
        for path in candidates {
            if has_folder.contains(path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            let Some(same_size) = orphans.get_mut(&meta.len()) else {
                continue;
            };
            let Some((_, sha256)) = fingerprint(path) else {
                continue;
            };
            if let Some(at) = same_size.iter().position(|o| o.2 == sha256) {
                let (old, folder, _) = same_size.remove(at);
                moves.push((old, folder, path.clone()));
            }
        }

        let mut songs = self.songs.lock();
        let mut moved = 0;
        for (old, folder, new) in moves {
            // Only if nothing happened to either of them meanwhile.
            if songs.entries.get(&old).map(|e| &e.folder) != Some(&folder)
                || songs.entries.contains_key(&new)
            {
                continue;
            }
            let file = folder.join(SONG_FILE);
            let Some(mut song) = song_files::read::<SongFile>(&file)? else {
                continue;
            };
            song.source.path = new.to_string_lossy().into_owned();
            song_files::write(&file, &song)?;
            songs.entries.remove(&old);
            songs.reset.push(old);
            let folder = songs.move_home(&new, &folder);
            songs.adopt(&new, &folder);
            moved += 1;
        }
        if moved > 0 {
            self.songs_generation.fetch_add(1, Ordering::Relaxed);
        }
        Ok(moved)
    }

    /// Lets the song folders that do not remember the size and content of their music file
    /// yet (made before that was recorded) take them now, while the file is where they
    /// expect it. Returns how many did.
    #[profiling::function]
    pub fn fingerprint_songs(&self) -> Result<usize> {
        let entries: Vec<(PathBuf, PathBuf)> = {
            let songs = self.songs.lock();
            songs
                .entries
                .iter()
                .map(|(source, e)| (source.clone(), e.folder.clone()))
                .collect()
        };
        let mut done = 0;
        for (source, folder) in entries {
            let file = folder.join(SONG_FILE);
            let known = matches!(
                song_files::read::<SongFile>(&file),
                Ok(Some(song)) if !song.source.sha256.is_empty()
            );
            if known {
                continue;
            }
            let Some((size, sha256)) = fingerprint(&source) else {
                continue;
            };
            let mut songs = self.songs.lock();
            if songs.entries.get(&source).map(|e| &e.folder) != Some(&folder) {
                continue;
            }
            let Some(mut song) = song_files::read::<SongFile>(&file)? else {
                continue;
            };
            (song.source.size, song.source.sha256) = (size, sha256);
            song_files::write(&file, &song)?;
            songs.wrote(&source);
            done += 1;
        }
        Ok(done)
    }

    fn lookup(&self, songs: &mut Songs, source: &Path) -> Lookup {
        let found = songs.lookup(source);
        if matches!(found, Lookup::Deleted) {
            self.songs_generation.fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// The folder of a song; `None` if it has none (any more).
    #[profiling::function]
    pub fn song_folder(&self, track_id: i64) -> Result<Option<PathBuf>> {
        let Some(track) = self.track_row(track_id)? else {
            return Ok(None);
        };
        let mut songs = self.songs.lock();
        Ok(match self.lookup(&mut songs, &track.path) {
            Lookup::Found(dir) => Some(dir),
            _ => None,
        })
    }

    /// Makes the folder of a song if it has none, and returns it. Called where work on a
    /// song starts; what the work finds is only stored while the folder is still there.
    #[profiling::function]
    pub fn create_song_folder(&self, track_id: i64) -> Result<PathBuf> {
        self.write_dir(track_id, Mode::Create, |dir| Ok(dir.to_path_buf()))
    }

    /// The folder a separation of the song with `model` is written to: `<song folder>/<model>`.
    /// Makes the song folder if the song has none.
    #[profiling::function]
    pub fn separation_dir(&self, track_id: i64, model: &str) -> Result<PathBuf> {
        Ok(self.create_song_folder(track_id)?.join(model))
    }

    /// Runs `f` on the song's folder, with the lock held; `None` without a folder.
    fn read_dir<T>(
        &self,
        track_id: i64,
        f: impl FnOnce(&Path) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let Some(track) = self.track_row(track_id)? else {
            return Ok(None);
        };
        let mut songs = self.songs.lock();
        match self.lookup(&mut songs, &track.path) {
            Lookup::Found(dir) => f(&dir),
            _ => Ok(None),
        }
    }

    /// Runs `f` on the folder a write to the song goes to, with the lock held.
    fn write_dir<T>(
        &self,
        track_id: i64,
        mode: Mode,
        f: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        let track = self.known_track(track_id)?;
        let mut songs = self.songs.lock();
        let dir = songs.dir_for_write(&track, mode);
        if dir.is_err() {
            // Whatever it was, someone may want to know that the song is not what it was.
            self.songs_generation.fetch_add(1, Ordering::Relaxed);
        }
        let result = f(&dir?);
        songs.wrote(&track.path);
        result
    }

    fn song(&self, track_id: i64) -> Result<Option<SongFile>> {
        self.read_dir(track_id, |dir| song_files::read(&dir.join(SONG_FILE)))
    }

    fn file<T: serde::de::DeserializeOwned>(&self, track_id: i64, name: &str) -> Result<Option<T>> {
        self.read_dir(track_id, |dir| song_files::read(&dir.join(name)))
    }

    /// Changes `song.json`.
    fn edit_song<T>(
        &self,
        track_id: i64,
        mode: Mode,
        f: impl FnOnce(&mut SongFile) -> Result<T>,
    ) -> Result<T> {
        self.edit_song_in(track_id, mode, |song, _| f(song))
    }

    /// Changes `song.json`, and whatever else in the song's folder.
    fn edit_song_in<T>(
        &self,
        track_id: i64,
        mode: Mode,
        f: impl FnOnce(&mut SongFile, &Path) -> Result<T>,
    ) -> Result<T> {
        let track = self.known_track(track_id)?;
        self.write_dir(track_id, mode, |dir| {
            let path = dir.join(SONG_FILE);
            let mut song: SongFile = song_files::read(&path)?
                .ok_or_else(|| anyhow!("the folder of '{}' was deleted", track.title))?;
            let before = song.clone();
            // The tags as they are now, for whoever reads the file; the path stays.
            song.source = Source {
                path: before.source.path.clone(),
                size: before.source.size,
                sha256: before.source.sha256.clone(),
                ..source_of(&track)
            };
            let result = f(&mut song, dir)?;
            if song != before {
                song_files::write(&path, &song)?;
            }
            Ok(result)
        })
    }

    /// For results of the analysis: stored only while the song's folder is there.
    pub(super) fn store_results<T>(
        &self,
        track_id: i64,
        f: impl FnOnce(&mut SongFile, &Path) -> Result<T>,
    ) -> Result<T> {
        self.edit_song_in(track_id, Mode::Existing, f)
    }

    // ---- separations ----------------------------------------------------------------------

    /// Records a finished separation, replacing an earlier one with the same model. `stems`
    /// is `(name, path)` in display order; the files are in the folder [`Store::separation_dir`]
    /// gave.
    #[profiling::function]
    pub fn save_separation(
        &self,
        track_id: i64,
        model: &str,
        stems: &[(String, PathBuf)],
    ) -> Result<()> {
        self.write_dir(track_id, Mode::Existing, |dir| {
            let folder = dir.join(model);
            let mut rows = Vec::new();
            for (name, path) in stems {
                let file = path.file_name().map(|f| f.to_string_lossy().into_owned());
                let Some(file) = file.filter(|_| path.parent() == Some(folder.as_path())) else {
                    bail!(
                        "stem '{name}' is not in the song's folder ({})",
                        folder.display()
                    );
                };
                rows.push(StemFile {
                    name: name.clone(),
                    file,
                    ..Default::default()
                });
            }
            // Later than every other separation of the song, whatever the clock says.
            let latest = separations(dir)
                .iter()
                .map(|s| s.separated_at_unix_ms)
                .max()
                .unwrap_or(0);
            let file = SeparationFile {
                format: FORMAT,
                model: model.to_string(),
                separated_at_unix_ms: now_ms().max(latest + 1),
                stems: rows,
            };
            song_files::write(&folder.join(SEPARATION_FILE), &file)
        })
    }

    /// The most recent finished separation of a track.
    #[profiling::function]
    pub fn separation_for_track(&self, track_id: i64) -> Result<Option<Separation>> {
        self.separation(track_id, None)
    }

    /// Models a track has stems of, most recent first.
    #[profiling::function]
    pub fn separated_models(&self, track_id: i64) -> Result<Vec<String>> {
        let models = self.read_dir(track_id, |dir| {
            Ok(Some(
                separations(dir).into_iter().map(|s| s.model).collect(),
            ))
        })?;
        Ok(models.unwrap_or_default())
    }

    /// The separation of a track made with `model`, or the most recent one for `None`. A
    /// separation counts while all of its stem files are there.
    #[profiling::function]
    pub fn separation(&self, track_id: i64, model: Option<&str>) -> Result<Option<Separation>> {
        self.read_dir(track_id, |dir| {
            Ok(separations(dir)
                .into_iter()
                .find(|s| model.is_none_or(|m| m == s.model))
                .map(|s| separation_of(track_id, dir, s)))
        })
    }

    fn edit_stem(
        &self,
        track_id: i64,
        model: &str,
        stem: &str,
        f: impl FnOnce(&mut StemFile),
    ) -> Result<()> {
        self.write_dir(track_id, Mode::Existing, |dir| {
            let path = dir.join(model).join(SEPARATION_FILE);
            let mut file: SeparationFile = song_files::read(&path)?
                .ok_or_else(|| anyhow!("the stems made with {model} are gone"))?;
            if let Some(s) = file.stems.iter_mut().find(|s| s.name == stem) {
                f(s);
                song_files::write(&path, &file)?;
            }
            Ok(())
        })
    }

    /// Saves the mixer state of one stem of a separation.
    #[profiling::function]
    pub fn update_stem_mix(
        &self,
        track_id: i64,
        model: &str,
        stem: &str,
        gain_db: f64,
        muted: bool,
        soloed: bool,
    ) -> Result<()> {
        self.edit_stem(track_id, model, stem, |s| {
            (s.gain_db, s.muted, s.soloed) = (gain_db, muted, soloed);
        })
    }

    /// Saves what a stem's track shows (`wave` or `notes`) and whether its lyrics are visible.
    #[profiling::function]
    pub fn update_stem_view(
        &self,
        track_id: i64,
        model: &str,
        stem: &str,
        view: &str,
        show_lyrics: bool,
    ) -> Result<()> {
        self.edit_stem(track_id, model, stem, |s| {
            s.view = view.to_string();
            s.show_lyrics = show_lyrics;
        })
    }

    // ---- tempo map ------------------------------------------------------------------------

    #[profiling::function]
    pub fn load_tempo_map(&self, track_id: i64) -> Result<TempoMap> {
        let tempo = self.song(track_id)?.and_then(|s| s.tempo);
        Ok(tempo.map(|t| t.map()).unwrap_or_default())
    }

    /// Saves the tempo map the user made or changed.
    #[profiling::function]
    pub fn save_tempo_map(&self, track_id: i64, map: &TempoMap) -> Result<()> {
        self.edit_song(track_id, Mode::Create, |song| {
            song.tempo = Some(TempoFile::of(map));
            Ok(())
        })
    }

    /// Saves the tempo map the analysis found: only while the song's folder is there.
    #[profiling::function]
    pub fn save_detected_tempo_map(&self, track_id: i64, map: &TempoMap) -> Result<()> {
        self.edit_song(track_id, Mode::Existing, |song| {
            song.tempo = Some(TempoFile::of(map));
            Ok(())
        })
    }

    /// True once a tempo map was saved for the track, by the user or by the analysis.
    #[profiling::function]
    pub fn has_tempo_map(&self, track_id: i64) -> Result<bool> {
        Ok(self.song(track_id)?.is_some_and(|s| s.tempo.is_some()))
    }

    // ---- practice -------------------------------------------------------------------------

    /// The speed and pitch the song was last played at; as recorded for a song that was
    /// never played otherwise.
    #[profiling::function]
    pub fn practice(&self, track_id: i64) -> Result<Practice> {
        Ok(self.song(track_id)?.map(|s| s.practice).unwrap_or_default())
    }

    /// Remembers the speed and pitch the user plays the song at. A song without a folder
    /// gets one only for something other than the recorded speed and pitch.
    #[profiling::function]
    pub fn save_practice(&self, track_id: i64, practice: Practice) -> Result<()> {
        if practice == Practice::default() && self.song_folder(track_id)?.is_none() {
            return Ok(());
        }
        self.edit_song(track_id, Mode::Create, |song| {
            song.practice = practice;
            Ok(())
        })
    }

    // ---- the original recording -----------------------------------------------------------

    /// How the original recording is mixed in the song view.
    #[profiling::function]
    pub fn original_mix(&self, track_id: i64) -> Result<OriginalMix> {
        Ok(self.song(track_id)?.map(|s| s.original).unwrap_or_default())
    }

    /// Remembers the volume of the original recording and a mute set by hand. A song
    /// without a folder gets one only for something other than what the app sets.
    #[profiling::function]
    pub fn save_original_mix(&self, track_id: i64, mix: OriginalMix) -> Result<()> {
        if mix == OriginalMix::default() && self.song_folder(track_id)?.is_none() {
            return Ok(());
        }
        self.edit_song(track_id, Mode::Create, |song| {
            song.original = mix;
            Ok(())
        })
    }

    /// Where the waveform of the song's music file is cached: in the song's folder, never
    /// next to the music file. `None` for a song without a folder.
    pub fn original_peaks_cache(&self, track_id: i64) -> Result<Option<PathBuf>> {
        Ok(self
            .song_folder(track_id)?
            .map(|dir| dir.join(song_files::ORIGINAL_PEAKS_FILE)))
    }

    // ---- sections -------------------------------------------------------------------------

    #[profiling::function]
    pub fn sections(&self, track_id: i64) -> Result<Vec<Section>> {
        let mut sections = self.song(track_id)?.map(|s| s.sections).unwrap_or_default();
        for s in &mut sections {
            s.track_id = track_id;
        }
        sections.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        Ok(sections)
    }

    #[profiling::function]
    pub fn insert_section(
        &self,
        track_id: i64,
        name: &str,
        start_s: f64,
        end_s: f64,
        color: u32,
    ) -> Result<Section> {
        self.edit_song(track_id, Mode::Create, |song| {
            let section = Section {
                id: song.next_id(),
                track_id,
                name: name.to_string(),
                start_s,
                end_s,
                color,
            };
            song.sections.push(section.clone());
            Ok(section)
        })
    }

    /// Saves an edited section.
    #[profiling::function]
    pub fn update_section(&self, s: &Section) -> Result<()> {
        self.edit_song(s.track_id, Mode::Existing, |song| {
            if let Some(stored) = song.sections.iter_mut().find(|x| x.id == s.id) {
                *stored = s.clone();
            }
            Ok(())
        })
    }

    #[profiling::function]
    pub fn delete_section(&self, track_id: i64, id: i64) -> Result<()> {
        self.edit_song(track_id, Mode::Existing, |song| {
            song.sections.retain(|s| s.id != id);
            Ok(())
        })
    }

    /// Replaces all sections of a track with the given ones. Nothing records where a
    /// section came from: whoever calls this decides that the song's sections may go (the
    /// analysis does so for a song without sections, or when asked to overwrite them).
    #[profiling::function]
    pub fn replace_sections(&self, track_id: i64, sections: &[AutoSection]) -> Result<()> {
        self.edit_song(track_id, Mode::Existing, |song| {
            song.sections.clear();
            for (name, start_s, end_s, color) in sections {
                song.sections.push(Section {
                    id: song.next_id(),
                    track_id,
                    name: name.clone(),
                    start_s: *start_s,
                    end_s: *end_s,
                    color: *color,
                });
            }
            Ok(())
        })
    }

    // ---- analysis -------------------------------------------------------------------------

    #[profiling::function]
    pub fn analysis(&self, track_id: i64) -> Result<Option<Analysis>> {
        Ok(self.song(track_id)?.and_then(|s| s.analysis))
    }

    #[profiling::function]
    pub fn beats(&self, track_id: i64) -> Result<Vec<Beat>> {
        let file: Option<BeatsFile> = self.file(track_id, BEATS_FILE)?;
        let mut beats = file.map(|f| f.beats).unwrap_or_default();
        beats.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
        Ok(beats)
    }

    #[profiling::function]
    pub fn chords(&self, track_id: i64) -> Result<Vec<Chord>> {
        let mut chords = self.song(track_id)?.map(|s| s.chords).unwrap_or_default();
        chords.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        Ok(chords)
    }

    /// Stores a chord the user set: a new one, or with `id` an existing one that was renamed,
    /// moved or resized. Chords never overlap: whatever lies under the chord is cut back,
    /// split or removed. Returns the chord's id.
    #[profiling::function]
    pub fn put_chord(
        &self,
        track_id: i64,
        id: Option<i64>,
        start_s: f64,
        end_s: f64,
        label: &str,
    ) -> Result<i64> {
        self.edit_song(track_id, Mode::Create, |song| {
            let mut split = Vec::new();
            let mut next_id = song.next_id();
            song.chords.retain_mut(|c| {
                if Some(c.id) == id || c.end_s <= start_s || c.start_s >= end_s {
                    return true;
                }
                let (before, after) = (start_s - c.start_s > 1e-6, c.end_s - end_s > 1e-6);
                match (before, after) {
                    (false, false) => return false,
                    (true, false) => c.end_s = start_s,
                    (false, true) => c.start_s = end_s,
                    (true, true) => {
                        split.push(Chord {
                            id: next_id,
                            start_s: end_s,
                            end_s: c.end_s,
                            label: c.label.clone(),
                        });
                        next_id += 1;
                        c.end_s = start_s;
                    }
                }
                true
            });
            song.chords.extend(split);
            let id = match id.filter(|id| song.chords.iter().any(|c| c.id == *id)) {
                Some(id) => {
                    let chord = song.chords.iter_mut().find(|c| c.id == id).expect("found");
                    (chord.start_s, chord.end_s) = (start_s, end_s);
                    chord.label = label.to_string();
                    id
                }
                None => {
                    song.chords.push(Chord {
                        id: next_id,
                        start_s,
                        end_s,
                        label: label.to_string(),
                    });
                    next_id
                }
            };
            song.chords.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
            Ok(id)
        })
    }

    #[profiling::function]
    pub fn delete_chord(&self, track_id: i64, id: i64) -> Result<()> {
        self.edit_song(track_id, Mode::Existing, |song| {
            song.chords.retain(|c| c.id != id);
            Ok(())
        })
    }

    /// All notes of a track, ordered by stem and start.
    #[profiling::function]
    pub fn notes(&self, track_id: i64) -> Result<Vec<Note>> {
        let file: Option<NotesFile> = self.file(track_id, NOTES_FILE)?;
        let mut notes = Vec::new();
        for (stem, list) in file.map(|f| f.stems).unwrap_or_default() {
            let from = notes.len();
            notes.extend(list.into_iter().map(|n| Note {
                stem: stem.clone(),
                ..n
            }));
            notes[from..]
                .sort_by(|a, b| a.start_s.total_cmp(&b.start_s).then(a.pitch.cmp(&b.pitch)));
        }
        Ok(notes)
    }

    #[profiling::function]
    pub fn drum_beats(&self, track_id: i64) -> Result<Vec<DrumBeat>> {
        Ok(self
            .song(track_id)?
            .map(|s| s.drum_beats)
            .unwrap_or_default())
    }

    #[profiling::function]
    pub fn key_changes(&self, track_id: i64) -> Result<Vec<KeyChange>> {
        let mut keys = self
            .song(track_id)?
            .map(|s| s.key_changes)
            .unwrap_or_default();
        keys.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        Ok(keys)
    }

    #[profiling::function]
    pub fn checks(&self, track_id: i64) -> Result<Vec<Check>> {
        Ok(self.song(track_id)?.map(|s| s.checks).unwrap_or_default())
    }

    #[profiling::function]
    pub fn stem_activity(&self, track_id: i64) -> Result<Vec<StemActivity>> {
        let mut activity = self
            .song(track_id)?
            .map(|s| s.stem_activity)
            .unwrap_or_default();
        activity.sort_by(|a, b| a.stem.cmp(&b.stem).then(a.start_s.total_cmp(&b.start_s)));
        Ok(activity)
    }

    // ---- lyrics ---------------------------------------------------------------------------

    /// Stores the transcribed lyrics of a track, replacing earlier ones.
    #[profiling::function]
    pub fn save_lyrics(
        &self,
        track_id: i64,
        language: &str,
        model: &str,
        words: &[Word],
    ) -> Result<()> {
        self.write_dir(track_id, Mode::Existing, |dir| {
            let file = LyricsFile {
                format: FORMAT,
                language: language.to_string(),
                model: model.to_string(),
                words: words.to_vec(),
            };
            song_files::write(&dir.join(LYRICS_FILE), &file)
        })
    }

    #[profiling::function]
    pub fn lyrics(&self, track_id: i64) -> Result<Vec<Word>> {
        let file: Option<LyricsFile> = self.file(track_id, LYRICS_FILE)?;
        let mut words = file.map(|f| f.words).unwrap_or_default();
        words.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        Ok(words)
    }

    /// `(language, model)` of the stored lyrics; `None` if the song was never transcribed.
    #[profiling::function]
    pub fn lyrics_info(&self, track_id: i64) -> Result<Option<(String, String)>> {
        let file: Option<LyricsFile> = self.file(track_id, LYRICS_FILE)?;
        Ok(file.map(|f| (f.language, f.model)))
    }
}
