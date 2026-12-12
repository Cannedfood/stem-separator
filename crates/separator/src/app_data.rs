//! Deleting what the app keeps on disk, kind by kind ("Delete app data" in the settings).
//! The music files are never touched.

use std::path::Path;

use anyhow::{Context, Result};
use stem_core::Settings;
use stem_core::store::song_files::is_song_folder;

use crate::models;

/// Which kinds of app data to delete.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppData {
    /// The song folders in the stems folder of every library folder: stems, analysis,
    /// lyrics and everything changed by hand.
    pub songs: bool,
    /// The library database and the covers. A scan makes them again.
    pub cache: bool,
    /// The downloaded models.
    pub models: bool,
    /// The settings file.
    pub settings: bool,
}

impl AppData {
    pub fn any(self) -> bool {
        self.songs || self.cache || self.models || self.settings
    }
}

/// Deletes the chosen kinds. The library database must not be open any more when the
/// cache is among them (`Store::close_database`).
#[profiling::function]
pub fn delete(settings: &Settings, settings_path: &Path, what: AppData) -> Result<()> {
    if what.songs {
        for folder in &settings.library_folders {
            let stems = folder.stems_dir();
            // A stems folder with a library folder in it (the library folder itself, say)
            // has folders of music in it: those stay even when they are empty.
            let shared = settings
                .library_folders
                .iter()
                .any(|f| f.path.starts_with(&stems));
            delete_song_folders(&stems, !shared)
                .with_context(|| format!("deleting the song data in {}", stems.display()))?;
        }
    }
    if what.models {
        let dir = settings.models_dir();
        delete_models(&dir).with_context(|| format!("deleting the models in {}", dir.display()))?;
    }
    if what.cache {
        let db = settings.db_path();
        for suffix in ["", "-wal", "-shm"] {
            let mut file = db.clone().into_os_string();
            file.push(suffix);
            remove_file(Path::new(&file))?;
        }
        if let Some(dir) = db.parent() {
            remove_dir_all(&dir.join("covers"))?;
            std::fs::remove_dir(dir).ok();
        }
    }
    if what.settings {
        remove_file(settings_path)?;
        if let Some(dir) = settings_path.parent() {
            std::fs::remove_dir(dir).ok();
        }
    }
    Ok(())
}

/// Deletes every song folder below `stems`, and with `tidy` the folders that are empty
/// after that, `stems` included. Nothing else in there is touched.
fn delete_song_folders(stems: &Path, tidy: bool) -> Result<()> {
    let mut walk = walkdir::WalkDir::new(stems).into_iter();
    let mut song_folders = Vec::new();
    while let Some(entry) = walk.next() {
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_dir() && is_song_folder(entry.path()) {
            walk.skip_current_dir();
            song_folders.push(entry.into_path());
        }
    }
    for folder in song_folders {
        remove_dir_all(&folder)?;
    }
    if tidy {
        // Deepest first; a folder with something left in it stays.
        for entry in walkdir::WalkDir::new(stems)
            .contents_first(true)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_dir() {
                std::fs::remove_dir(entry.path()).ok();
            }
        }
    }
    Ok(())
}

/// Deletes every model in `dir`, and the folder if nothing else was in it: it may be a
/// folder the user chose, with other things in it.
fn delete_models(dir: &Path) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json")
            && let Some(name) = path.file_stem().and_then(|n| n.to_str())
        {
            models::remove_model(dir, name)?;
        }
    }
    std::fs::remove_dir(dir).ok();
    Ok(())
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("deleting {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn remove_dir_all(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("deleting {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stem_core::settings::LibraryFolder;

    #[test]
    fn deletes_what_was_chosen_and_never_the_music() {
        let root = std::env::temp_dir().join(format!("stem-app-data-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let write = |path: &Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        };
        // One library folder with the default stems folder, one that is its own.
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("Album/Song.mp3"));
        write(&a.join("stems/Album/Song.mp3.stems/song.json"));
        write(&a.join("stems/Album/Song.mp3.stems/htdemucs/drums.flac"));
        write(&b.join("Album/Song.mp3"));
        write(&b.join("Album/Song.mp3.stems/song.json"));
        std::fs::create_dir_all(b.join("Empty")).unwrap();
        let models = root.join("models");
        write(&models.join("htdemucs.onnx"));
        std::fs::write(
            models.join("htdemucs.json"),
            r#"{"name": "htdemucs", "sources": [], "sample_rate": 44100, "channels": 2,
                "segment_samples": 1, "nfft": 1, "hop": 1,
                "files": [{"file": "htdemucs.onnx", "sha256": "", "size": 1, "weights": []}]}"#,
        )
        .unwrap();
        write(&models.join("notes.txt"));
        let cache = root.join("cache");
        write(&cache.join("library.db"));
        write(&cache.join("covers/1.jpg"));
        let settings_path = root.join("config/settings.toml");
        write(&settings_path);
        let settings = Settings {
            library_folders: vec![
                a.clone().into(),
                LibraryFolder {
                    path: b.clone(),
                    stems_dir: Some(b.clone()),
                },
            ],
            models_dir: Some(models.clone()),
            cache_dir: Some(cache.clone()),
            ..Settings::default()
        };

        let songs = AppData {
            songs: true,
            ..AppData::default()
        };
        delete(&settings, &settings_path, songs).unwrap();
        assert!(!a.join("stems").exists());
        assert!(a.join("Album/Song.mp3").exists());
        assert!(!b.join("Album/Song.mp3.stems").exists());
        assert!(b.join("Album/Song.mp3").exists());
        // A folder of the library, not of the app.
        assert!(b.join("Empty").exists());
        assert!(cache.join("library.db").exists() && settings_path.exists());
        assert!(models.join("htdemucs.json").exists());

        let rest = AppData {
            songs: false,
            cache: true,
            models: true,
            settings: true,
        };
        delete(&settings, &settings_path, rest).unwrap();
        assert!(!cache.exists() && !settings_path.exists());
        assert!(!models.join("htdemucs.json").exists());
        assert!(!models.join("htdemucs.onnx").exists());
        // Not a model: it stays, and with it the folder.
        assert!(models.join("notes.txt").exists());
        std::fs::remove_dir_all(&root).ok();
    }
}
