//! Where stems live on disk: `<stems dir>/<Artist - Title>/<model>/<stem>.<format>`.
//!
//! The folder of a song is named so that a person browsing the stems folder can tell which
//! song it is, and the name is valid on Windows, macOS and Linux. The database stores the
//! full path of every stem file, so a song keeps the folder it once got: retagging a song
//! does not move its stems, and stems in any older layout keep loading from where they are.
//!
//! Until this layout, a song's folder was named by its track id (`<stems dir>/<id>/<model>/`).
//! [`migrate`] renames those folders once and points the database at the new place.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::store::Track;
use crate::{Settings, Store};

/// Longest folder name made from a song's tags. Short enough to leave room for a
/// "(2)" suffix within the 255 bytes most file systems allow, and for the model folder and
/// the file name within the 260 characters Windows allows a whole path by default.
const MAX_NAME_CHARS: usize = 100;
const MAX_NAME_BYTES: usize = 180;

/// Names Windows keeps for devices, with or without an extension, in any letter case.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Makes `text` a file or folder name that Windows, macOS and Linux all accept, or an empty
/// string if nothing usable is left.
pub fn sanitize(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    // Runs of white space become one space; none at the ends.
    let mut name = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    // A leading dot hides the folder on Unix; Windows drops trailing dots and spaces.
    let end_junk = |c: char| c == '.' || c == ' ';
    name = name.trim_start_matches(end_junk).to_string();
    let mut cut = name.len();
    for (chars, (at, _)) in name.char_indices().enumerate() {
        if chars == MAX_NAME_CHARS || at > MAX_NAME_BYTES {
            cut = at;
            break;
        }
    }
    while cut > MAX_NAME_BYTES {
        cut = name[..cut]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at);
    }
    name.truncate(cut);
    name = name.trim_end_matches(end_junk).to_string();
    let device = name.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(device)) {
        name.insert(0, '_');
    }
    name
}

/// The folder name a song gets from its tags: "Artist - Title", the title alone without an
/// artist, the name of the music file without a title, and "Track <id>" if all else fails.
pub fn folder_name(track: &Track) -> String {
    let title = track.title.trim();
    let artist = track.artist.trim();
    let from_tags = match (artist.is_empty(), title.is_empty()) {
        (false, false) => format!("{artist} - {title}"),
        (true, false) => title.to_string(),
        (_, true) => track
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let name = sanitize(&from_tags);
    if name.is_empty() {
        format!("Track {}", track.id)
    } else {
        name
    }
}

/// Two names that differ only in letter case are the same folder on Windows and macOS.
fn key(name: &str) -> String {
    name.to_lowercase()
}

/// The song folder that holds `path`, if it is `<root>/<folder>/<model>/<file>`.
fn folder_of(root: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(root).ok()?;
    let mut parts = rest.components();
    let folder = parts.next()?;
    (parts.count() == 2).then(|| folder.as_os_str().to_string_lossy().into_owned())
}

/// Which song each folder in the stems dir belongs to, according to the database.
struct Folders {
    /// Lower-cased folder name → (track id, the name as written).
    owners: HashMap<String, (i64, String)>,
}

impl Folders {
    fn new(root: &Path, files: &[(i64, i64, PathBuf)]) -> Self {
        let mut owners = HashMap::new();
        for (_, track_id, path) in files {
            if let Some(folder) = folder_of(root, path) {
                owners.entry(key(&folder)).or_insert((*track_id, folder));
            }
        }
        Self { owners }
    }

    /// The folder for `track`: the one it already has, or else a free one named after it.
    /// `blocked` rules out further names (folders on disk that nothing is known about).
    fn pick(&self, track: &Track, blocked: impl Fn(&str) -> bool) -> String {
        let wanted = folder_name(track);
        let old_layout = track.id.to_string();
        let mut own: Vec<&String> = self
            .owners
            .values()
            .filter(|(id, name)| *id == track.id && (*name != old_layout || wanted == old_layout))
            .map(|(_, name)| name)
            .collect();
        own.sort();
        if let Some(name) = own.first() {
            return (*name).clone();
        }
        (1..)
            .map(|n| match n {
                1 => wanted.clone(),
                n => format!("{wanted} ({n})"),
            })
            .find(|name| !self.owners.contains_key(&key(name)) && !blocked(name))
            .expect("an endless range")
    }

    fn claim(&mut self, track_id: i64, name: &str) {
        self.owners.insert(key(name), (track_id, name.to_string()));
    }
}

/// The folder a new separation of `track` with `model` is written to. Other separations of
/// the same song are in the same song folder, next to it.
pub fn separation_dir(
    store: &Store,
    settings: &Settings,
    track: &Track,
    model: &str,
) -> Result<PathBuf> {
    let root = settings.stems_dir();
    let folders = Folders::new(&root, &store.stem_files()?);
    Ok(root.join(folders.pick(track, |_| false)).join(model))
}

/// The folder to show someone who asks for the stems of a separation: the one its files are
/// in. `None` if there are no stems or the folder is gone.
pub fn folder_to_open(stems: &[PathBuf]) -> Option<PathBuf> {
    let dir = stems.first()?.parent()?;
    dir.is_dir().then(|| dir.to_path_buf())
}

/// What [`migrate`] did.
#[derive(Debug, Default)]
pub struct Migration {
    /// Song folders that got their new name.
    pub moved: usize,
    /// What could not be moved and why; those stems stay where they are and keep working.
    pub problems: Vec<String>,
}

/// Renames the song folders of the old layout (`<stems dir>/<track id>/`) to their readable
/// names and updates the stem paths in the database. Only renames within the stems dir: no
/// file is copied, deleted or overwritten. A folder that cannot be renamed (in use, read-only
/// disk) is left alone and tried again the next time. Safe to run on every start.
pub fn migrate(store: &Store, settings: &Settings) -> Result<Migration> {
    let root = settings.stems_dir();
    let files = store.stem_files()?;
    let mut folders = Folders::new(&root, &files);
    let mut old: BTreeMap<i64, Vec<(i64, PathBuf)>> = BTreeMap::new();
    for (stem_id, track_id, path) in &files {
        if folder_of(&root, path).is_some_and(|f| f == track_id.to_string()) {
            old.entry(*track_id)
                .or_default()
                .push((*stem_id, path.clone()));
        }
    }

    let mut done = Migration::default();
    for (track_id, stems) in old {
        let Some(track) = store.track(track_id)? else {
            continue;
        };
        let from = root.join(track_id.to_string());
        // A folder on disk that the database does not know is someone else's, unless the old
        // folder is gone: then it is this song's, renamed by a run that was interrupted
        // before it could update the database.
        let name = folders.pick(&track, |name| from.exists() && root.join(name).exists());
        let to = root.join(&name);
        if to == from {
            continue;
        }
        if from.is_dir()
            && let Err(e) = move_folder(&from, &to)
        {
            done.problems
                .push(format!("{} → {}: {e}", from.display(), to.display()));
        }
        let moved: Vec<(i64, PathBuf)> = stems
            .iter()
            .filter_map(|(id, path)| {
                let new = to.join(path.strip_prefix(&from).ok()?);
                (new.exists() && !path.exists()).then_some((*id, new))
            })
            .collect();
        if !moved.is_empty() {
            store.set_stem_paths(&moved)?;
            folders.claim(track_id, &name);
            done.moved += 1;
        }
    }
    Ok(done)
}

/// Renames `from` to `to`. If `to` exists already (the song got a separation in the new
/// layout before its old folder could be moved), the entries of `from` move into it instead,
/// except where one of the same name is there.
fn move_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    if !to.exists() {
        return std::fs::rename(from, to);
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if !dest.exists() {
            std::fs::rename(entry.path(), dest)?;
        }
    }
    // Only goes away if nothing was left behind.
    std::fs::remove_dir(from).ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewTrack;

    fn track(id: i64, artist: &str, title: &str) -> Track {
        Track {
            id,
            path: PathBuf::from(format!("/music/file {id}.mp3")),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration_s: 1.0,
            missing: false,
            separated: false,
        }
    }

    #[test]
    fn names_from_tags() {
        assert_eq!(
            folder_name(&track(1, "Daft Punk", "Da Funk")),
            "Daft Punk - Da Funk"
        );
        assert_eq!(folder_name(&track(1, "", "Da Funk")), "Da Funk");
        assert_eq!(folder_name(&track(7, "Daft Punk", " ")), "file 7");
        assert_eq!(folder_name(&track(7, "", "???")), "___");
        assert_eq!(folder_name(&track(7, "", "...")), "Track 7");
        // Other scripts and accents stay as they are.
        assert_eq!(
            folder_name(&track(1, "Sigur Rós", "Hoppípolla")),
            "Sigur Rós - Hoppípolla"
        );
        assert_eq!(
            folder_name(&track(1, "椎名林檎", "丸の内")),
            "椎名林檎 - 丸の内"
        );
    }

    #[test]
    fn awkward_names_are_valid_everywhere() {
        assert_eq!(
            sanitize("AC/DC: Back\\in <Black>?"),
            "AC_DC_ Back_in _Black__"
        );
        assert_eq!(sanitize("  What's   up\t\n doc  "), "What's up doc");
        assert_eq!(sanitize("a\u{0}b\u{1f}c"), "a b c");
        assert_eq!(sanitize("Wait..."), "Wait");
        assert_eq!(sanitize("Wait. . ."), "Wait");
        assert_eq!(sanitize("...And Justice for All"), "And Justice for All");
        assert_eq!(sanitize(".hidden"), "hidden");
        assert_eq!(sanitize(" . "), "");
        assert_eq!(sanitize("\"*\""), "___");
        for reserved in ["CON", "nul", "Com1", "LPT9", "aux.flac", "PRN .x"] {
            assert_eq!(sanitize(reserved), format!("_{reserved}"));
        }
        assert_eq!(sanitize("Console"), "Console");
        assert_eq!(sanitize("COM10"), "COM10");
    }

    #[test]
    fn long_names_are_cut_at_a_character() {
        let long = sanitize(&"a".repeat(500));
        assert_eq!(long.chars().count(), MAX_NAME_CHARS);
        // Four bytes each: the byte limit cuts first, and never inside a character.
        let emoji = sanitize(&"🎸".repeat(500));
        assert_eq!(emoji.len(), MAX_NAME_BYTES);
        assert_eq!(emoji.chars().count(), MAX_NAME_BYTES / 4);
        let cjk = sanitize(&"丸".repeat(500));
        assert!(cjk.len() <= MAX_NAME_BYTES && cjk.len() > MAX_NAME_BYTES - 3);
        // No trailing space or dot where the cut fell.
        let cut_at_space = sanitize(&format!("{} b", "a".repeat(MAX_NAME_CHARS - 1)));
        assert_eq!(cut_at_space, "a".repeat(MAX_NAME_CHARS - 1));
    }

    /// A store and settings in a fresh temp dir.
    fn sandbox(name: &str) -> (Store, Settings, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("stemsep-layout-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings {
            data_dir: dir.clone(),
            ..Settings::default()
        };
        (Store::open_in_memory().unwrap(), settings, dir)
    }

    fn add(store: &Store, file: &str, artist: &str, title: &str) -> Track {
        let id = store
            .upsert_track(&NewTrack {
                path: PathBuf::from(file),
                title: title.into(),
                artist: artist.into(),
                duration_s: 1.0,
                ..Default::default()
            })
            .unwrap();
        store.track(id).unwrap().unwrap()
    }

    /// Writes stem files into `dir` and records them as a separation.
    fn separate_into(store: &Store, track: &Track, model: &str, dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let mut rows = Vec::new();
        for stem in ["drums", "bass"] {
            let path = dir.join(format!("{stem}.flac"));
            std::fs::write(&path, format!("{stem} of {}", track.id)).unwrap();
            std::fs::write(dir.join(format!("{stem}.peaks")), "peaks").unwrap();
            rows.push((stem.to_string(), path));
        }
        store.save_separation(track.id, model, &rows).unwrap();
    }

    fn separate(store: &Store, settings: &Settings, track: &Track, model: &str) -> PathBuf {
        let dir = separation_dir(store, settings, track, model).unwrap();
        separate_into(store, track, model, &dir);
        dir
    }

    fn old_dir(settings: &Settings, track: &Track, model: &str) -> PathBuf {
        settings.stems_dir().join(track.id.to_string()).join(model)
    }

    /// Every stem of the track is a file with the content it was written with.
    fn assert_loads(store: &Store, track: &Track, model: &str) -> PathBuf {
        let separation = store.separation(track.id, Some(model)).unwrap().unwrap();
        assert_eq!(separation.stems.len(), 2);
        for stem in &separation.stems {
            assert_eq!(
                std::fs::read_to_string(&stem.path).unwrap(),
                format!("{} of {}", stem.name, track.id),
                "{}",
                stem.path.display()
            );
        }
        separation.stems[0].path.parent().unwrap().to_path_buf()
    }

    #[test]
    fn one_folder_per_song_and_models_inside() {
        let (store, settings, dir) = sandbox("new");
        let root = settings.stems_dir();
        let a = add(&store, "/m/a.mp3", "Queen", "Under Pressure");
        let b = add(&store, "/m/b.mp3", "Queen", "Under Pressure");
        let c = add(&store, "/m/c.mp3", "QUEEN", "under pressure");

        assert_eq!(
            separate(&store, &settings, &a, "htdemucs"),
            root.join("Queen - Under Pressure/htdemucs")
        );
        // Again, and with another model: the same song folder.
        assert_eq!(
            separate(&store, &settings, &a, "htdemucs"),
            root.join("Queen - Under Pressure/htdemucs")
        );
        assert_eq!(
            separate(&store, &settings, &a, "htdemucs_6s"),
            root.join("Queen - Under Pressure/htdemucs_6s")
        );
        // Another song with the same tags, and one that differs only in case.
        assert_eq!(
            separate(&store, &settings, &b, "htdemucs"),
            root.join("Queen - Under Pressure (2)/htdemucs")
        );
        assert_eq!(
            separate(&store, &settings, &c, "htdemucs"),
            root.join("QUEEN - under pressure (3)/htdemucs")
        );
        assert_eq!(
            separate(&store, &settings, &b, "htdemucs_6s"),
            root.join("Queen - Under Pressure (2)/htdemucs_6s")
        );
        for (t, model) in [
            (&a, "htdemucs"),
            (&a, "htdemucs_6s"),
            (&b, "htdemucs"),
            (&c, "htdemucs"),
        ] {
            assert_loads(&store, t, model);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_song_keeps_its_folder_when_its_tags_change() {
        let (store, settings, dir) = sandbox("retag");
        let a = add(&store, "/m/a.mp3", "", "Untitled");
        let first = separate(&store, &settings, &a, "htdemucs");
        let retagged = add(&store, "/m/a.mp3", "Queen", "Under Pressure");
        assert_eq!(retagged.id, a.id);
        let second = separate(&store, &settings, &retagged, "htdemucs_6s");
        assert_eq!(first.parent(), second.parent());
        assert_eq!(folder_to_open(&[first.join("drums.flac")]), Some(first));
        assert_eq!(folder_to_open(&[dir.join("gone/drums.flac")]), None);
        assert_eq!(folder_to_open(&[]), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn migration_renames_old_folders_and_nothing_is_lost() {
        let (store, settings, dir) = sandbox("migrate");
        let root = settings.stems_dir();
        let a = add(&store, "/m/a.mp3", "Queen", "Under Pressure");
        let b = add(&store, "/m/b.mp3", "Queen", "Under Pressure");
        let c = add(&store, "/m/c.mp3", "AC/DC", "T.N.T.");
        separate_into(&store, &a, "htdemucs", &old_dir(&settings, &a, "htdemucs"));
        separate_into(
            &store,
            &a,
            "htdemucs_6s",
            &old_dir(&settings, &a, "htdemucs_6s"),
        );
        separate_into(&store, &b, "htdemucs", &old_dir(&settings, &b, "htdemucs"));
        separate_into(&store, &c, "htdemucs", &old_dir(&settings, &c, "htdemucs"));
        // Stems somewhere else entirely (an earlier stems dir) are none of our business.
        let d = add(&store, "/m/d.mp3", "Elsewhere", "Song");
        let elsewhere = dir
            .join("old-stems")
            .join(d.id.to_string())
            .join("htdemucs");
        separate_into(&store, &d, "htdemucs", &elsewhere);

        let done = migrate(&store, &settings).unwrap();
        assert_eq!((done.moved, done.problems.len()), (3, 0), "{done:?}");
        assert_eq!(
            assert_loads(&store, &a, "htdemucs"),
            root.join("Queen - Under Pressure/htdemucs")
        );
        assert_eq!(
            assert_loads(&store, &a, "htdemucs_6s"),
            root.join("Queen - Under Pressure/htdemucs_6s")
        );
        assert_eq!(
            assert_loads(&store, &b, "htdemucs"),
            root.join("Queen - Under Pressure (2)/htdemucs")
        );
        assert_eq!(
            assert_loads(&store, &c, "htdemucs"),
            root.join("AC_DC - T.N.T/htdemucs")
        );
        assert_eq!(assert_loads(&store, &d, "htdemucs"), elsewhere);
        // The waveform caches came along, and the numbered folders are gone.
        assert!(root.join("AC_DC - T.N.T/htdemucs/drums.peaks").exists());
        let mut left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "AC_DC - T.N.T",
                "Queen - Under Pressure",
                "Queen - Under Pressure (2)"
            ]
        );

        // A second run finds nothing to do.
        let again = migrate(&store, &settings).unwrap();
        assert_eq!((again.moved, again.problems.len()), (0, 0));
        // And new separations of a migrated song go next to the migrated ones.
        assert_eq!(
            separation_dir(&store, &settings, &b, "htdemucs_ft").unwrap(),
            root.join("Queen - Under Pressure (2)/htdemucs_ft")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn migration_leaves_unknown_folders_alone_and_merges_into_the_songs_own() {
        let (store, settings, dir) = sandbox("merge");
        let root = settings.stems_dir();
        let a = add(&store, "/m/a.mp3", "Queen", "Under Pressure");
        let b = add(&store, "/m/b.mp3", "", "Solo");
        separate_into(&store, &a, "htdemucs", &old_dir(&settings, &a, "htdemucs"));
        // A folder of that name that the database knows nothing about.
        let stray = root.join("Queen - Under Pressure/htdemucs/drums.flac");
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(&stray, "someone else's").unwrap();
        // A song with stems in both layouts, the same model among them.
        separate_into(&store, &b, "htdemucs", &old_dir(&settings, &b, "htdemucs"));
        separate_into(
            &store,
            &b,
            "htdemucs_6s",
            &old_dir(&settings, &b, "htdemucs_6s"),
        );
        separate_into(&store, &b, "htdemucs_ft", &root.join("Solo/htdemucs_ft"));
        std::fs::create_dir_all(root.join("Solo/htdemucs_6s")).unwrap();
        std::fs::write(root.join("Solo/htdemucs_6s/keep.txt"), "in the way").unwrap();

        let done = migrate(&store, &settings).unwrap();
        assert_eq!((done.moved, done.problems.len()), (2, 0), "{done:?}");
        assert_eq!(
            assert_loads(&store, &a, "htdemucs"),
            root.join("Queen - Under Pressure (2)/htdemucs")
        );
        assert_eq!(std::fs::read_to_string(&stray).unwrap(), "someone else's");
        assert_eq!(
            assert_loads(&store, &b, "htdemucs"),
            root.join("Solo/htdemucs")
        );
        assert_eq!(
            assert_loads(&store, &b, "htdemucs_ft"),
            root.join("Solo/htdemucs_ft")
        );
        // The model whose folder was taken stays where it was, and still loads.
        assert_eq!(
            assert_loads(&store, &b, "htdemucs_6s"),
            old_dir(&settings, &b, "htdemucs_6s")
        );
        assert!(root.join("Solo/htdemucs_6s/keep.txt").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn migration_finishes_a_run_that_was_interrupted() {
        let (store, settings, dir) = sandbox("resume");
        let root = settings.stems_dir();
        let a = add(&store, "/m/a.mp3", "Queen", "Under Pressure");
        separate_into(&store, &a, "htdemucs", &old_dir(&settings, &a, "htdemucs"));
        // The folder was renamed, but the database still has the old paths.
        std::fs::rename(
            root.join(a.id.to_string()),
            root.join("Queen - Under Pressure"),
        )
        .unwrap();

        let done = migrate(&store, &settings).unwrap();
        assert_eq!((done.moved, done.problems.len()), (1, 0), "{done:?}");
        assert_eq!(
            assert_loads(&store, &a, "htdemucs"),
            root.join("Queen - Under Pressure/htdemucs")
        );

        // Stems that are simply gone: nothing to move, nothing changed.
        let b = add(&store, "/m/b.mp3", "", "Gone");
        separate_into(&store, &b, "htdemucs", &old_dir(&settings, &b, "htdemucs"));
        std::fs::remove_dir_all(root.join(b.id.to_string())).unwrap();
        let done = migrate(&store, &settings).unwrap();
        assert_eq!((done.moved, done.problems.len()), (0, 0), "{done:?}");
        assert_eq!(
            store.separation(b.id, None).unwrap().unwrap().stems[0].path,
            old_dir(&settings, &b, "htdemucs").join("drums.flac")
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_song_whose_name_is_its_own_number_is_not_mistaken_for_the_old_layout() {
        let (store, settings, dir) = sandbox("number");
        let root = settings.stems_dir();
        let a = add(&store, "/m/a.mp3", "", "1");
        assert_eq!(a.id, 1);
        assert_eq!(
            separate(&store, &settings, &a, "htdemucs"),
            root.join("1/htdemucs")
        );
        let done = migrate(&store, &settings).unwrap();
        assert_eq!((done.moved, done.problems.len()), (0, 0));
        assert_eq!(
            separation_dir(&store, &settings, &a, "htdemucs_6s").unwrap(),
            root.join("1/htdemucs_6s")
        );
        // Song 2 is called "1" too, and song 3 is called "2" while 2 still has an old folder.
        let b = add(&store, "/m/b.mp3", "", "1");
        separate_into(&store, &b, "htdemucs", &old_dir(&settings, &b, "htdemucs"));
        let c = add(&store, "/m/c.mp3", "", "2");
        assert_eq!(
            separation_dir(&store, &settings, &c, "htdemucs").unwrap(),
            root.join("2 (2)/htdemucs")
        );
        migrate(&store, &settings).unwrap();
        assert_eq!(
            assert_loads(&store, &b, "htdemucs"),
            root.join("1 (2)/htdemucs")
        );
        std::fs::remove_dir_all(dir).ok();
    }
}
