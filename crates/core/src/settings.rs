use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

/// Where the models are published; the model source of a fresh install.
pub const DEFAULT_MODELS_URL: &str = "https://aze.band/stems/models";

fn project_dirs() -> ProjectDirs {
    ProjectDirs::from("", "", "stem-separator").expect("no home directory")
}

/// `STEMSEP_CONFIG_DIR`: one folder that holds everything the app keeps outside the library
/// folders (used for development and tests), instead of the folders of the system.
fn sandbox() -> Option<PathBuf> {
    std::env::var_os("STEMSEP_CONFIG_DIR").map(PathBuf::from)
}

/// Where the settings file is: the config folder of the system
/// (`~/.config/stem-separator`, `~/Library/Application Support/stem-separator`,
/// `%APPDATA%\stem-separator\config`).
pub fn config_dir() -> PathBuf {
    sandbox().unwrap_or_else(|| project_dirs().config_dir().to_path_buf())
}

/// Where what can be made again is kept (the library database, the covers): the cache
/// folder of the system (`~/.cache/stem-separator`, `~/Library/Caches/stem-separator`,
/// `%LOCALAPPDATA%\stem-separator\cache`). Deleting it loses nothing: the next scan of the
/// library folders fills it again.
pub fn cache_dir() -> PathBuf {
    match sandbox() {
        Some(dir) => dir.join("cache"),
        None => project_dirs().cache_dir().to_path_buf(),
    }
}

/// Where the models are unless the settings name another folder: `models` in the data
/// folder of the system (`~/.local/share/stem-separator`,
/// `~/Library/Application Support/stem-separator`, `%APPDATA%\stem-separator\data`).
pub fn default_models_dir() -> PathBuf {
    match sandbox() {
        Some(dir) => dir.join("models"),
        None => project_dirs().data_dir().join("models"),
    }
}

/// Name of the folder a library folder keeps its song data in, unless another is chosen.
pub const STEMS_FOLDER: &str = "stems";

/// A folder of music files, and where what the app makes for them is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryFolder {
    pub path: PathBuf,
    /// Overrides `<path>/stems`. May be the library folder itself: the folder of a song is
    /// then next to its music file.
    pub stems_dir: Option<PathBuf>,
}

impl LibraryFolder {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            stems_dir: None,
        }
    }

    /// The folder the song folders of this library folder are in; its content mirrors the
    /// folders of the library folder.
    pub fn stems_dir(&self) -> PathBuf {
        self.stems_dir
            .clone()
            .unwrap_or_else(|| self.path.join(STEMS_FOLDER))
    }
}

impl From<PathBuf> for LibraryFolder {
    fn from(path: PathBuf) -> Self {
        Self::new(path)
    }
}

/// In the settings file a library folder is its path, or a table with `path` and
/// `stems_dir` if its stems are kept somewhere else.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum LibraryFolderRepr {
    Path(PathBuf),
    Table {
        path: PathBuf,
        #[serde(default)]
        stems_dir: Option<PathBuf>,
    },
}

impl Serialize for LibraryFolder {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.stems_dir {
            None => LibraryFolderRepr::Path(self.path.clone()),
            Some(stems) => LibraryFolderRepr::Table {
                path: self.path.clone(),
                stems_dir: Some(stems.clone()),
            },
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LibraryFolder {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match LibraryFolderRepr::deserialize(deserializer)? {
            LibraryFolderRepr::Path(path) => Self::new(path),
            LibraryFolderRepr::Table { path, stems_dir } => Self { path, stems_dir },
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The folders of music files, each with the folder its song data is kept in.
    pub library_folders: Vec<LibraryFolder>,
    /// Where the models are, if not in [`default_models_dir`]: a network drive, say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_dir: Option<PathBuf>,
    /// Used instead of [`cache_dir`] by tests and tools that make a library that is not
    /// the user's. Never in the settings file.
    #[serde(skip)]
    pub cache_dir: Option<PathBuf>,
    pub setup_completed: bool,
    /// The library and queue on the left are hidden, leaving the whole window to the song.
    pub sidebar_collapsed: bool,
    /// How the library is sorted: `title`, `artist`, `album` or `added`
    /// (`store::TrackOrder`).
    pub library_order: String,
    /// What the Left and Right arrow keys move the playhead by: `bar`, `grid`, `section`
    /// or `chord`.
    pub arrow_step: String,
    /// Which note stands for which piece of a drum kit (`drum_kit::NoteMap`): the kit a
    /// song's drums start with and the pieces offered to add to it.
    pub drum_notes: String,
    /// The music file of the song open when the app was last used, opened again on start.
    /// A path, not the library's id of the song: the library is made again by a scan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_song: Option<PathBuf>,
    pub separation: SeparationSettings,
    pub analysis: AnalysisSettings,
    pub audio: AudioSettings,
    pub queue: QueueSettings,
    /// Shortcuts that are not the defaults: the app's name of an action, and all of its
    /// shortcuts (key combinations like `ctrl-shift-k`, MIDI events like `midi:note:60`).
    pub shortcuts: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueSettings {
    /// Seconds after which a task that ended without a failure leaves the queue view;
    /// 0 keeps it until it is cleared by hand.
    pub clear_done_after_s: u32,
    /// How much of the machine's cores and of the memory the queue has to give out
    /// (three quarters of what there is) the tasks may use together, in percent. See
    /// [`QueueSettings::capacity`].
    pub cores_percent: u32,
    pub ram_percent: u32,
}

impl QueueSettings {
    /// What the queue gives out on this machine: at least one core and one gigabyte,
    /// whatever the percentages say.
    pub fn capacity(&self) -> crate::jobs::Resources {
        crate::jobs::Resources::of_this_machine().limited(self.cores_percent, self.ram_percent)
    }
}

impl Default for QueueSettings {
    fn default() -> Self {
        Self {
            clear_done_after_s: 10,
            cores_percent: 100,
            ram_percent: 100,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisSettings {
    /// Detect tempo, key, chords and sections the first time a song is opened with stems.
    pub auto: bool,
}

impl Default for AnalysisSettings {
    fn default() -> Self {
        Self { auto: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SeparationSettings {
    pub default_model: String,
    /// auto | cpu | gpu. `auto` uses the GPU when it can be initialised, otherwise the CPU.
    pub device: String,
    /// on_demand | upfront
    pub download_models: String,
    /// Where model files come from: a web address (`<base_url>/<file>`) or a folder of
    /// exported models. `None` is not written to the file, so it loads as the default again.
    pub models_base_url: Option<String>,
    /// flac | wav | ogg | mp3: the file format new stems are written in.
    pub stem_format: String,
    /// The bit rate of stems in a lossy format (ogg, mp3), in kbit/s.
    pub stem_kbps: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub output_device: String,
    /// The metronome clicks on the beats of the tempo map while a song plays.
    pub metronome: bool,
    /// How loud the metronome is, in dB ([`METRONOME_DB`]); 0 is the loudest it goes. Read
    /// it with [`AudioSettings::click_db`]. `None` only while a file without it is read.
    #[serde(default)]
    pub metronome_db: Option<f64>,
    /// What settings files held instead for a short while: a volume in percent, whose
    /// square was the level. Read so that such a file keeps its volume; never written.
    #[serde(default, rename = "metronome_volume", skip_serializing)]
    pub metronome_percent: Option<u32>,
    /// Playback starts after a count-in of clicks.
    pub count_in: bool,
    /// How many bars are counted in ([`COUNT_IN_BARS`]).
    pub count_in_bars: u32,
}

/// The range of [`AudioSettings::metronome_db`] and its default, and the range of
/// [`AudioSettings::count_in_bars`].
pub const METRONOME_DB: std::ops::RangeInclusive<f64> = -36.0..=0.0;
pub const DEFAULT_METRONOME_DB: f64 = -6.0;
pub const COUNT_IN_BARS: std::ops::RangeInclusive<u32> = 1..=4;

impl AudioSettings {
    /// The volume of the metronome in dB, within its range whatever the file says. A file
    /// that holds a percent value instead gives the same loudness, to the nearest dB.
    pub fn click_db(&self) -> f64 {
        let from_percent = || {
            let percent = self.metronome_percent?;
            Some((40.0 * (percent as f64 / 100.0).log10()).round())
        };
        self.metronome_db
            .or_else(from_percent)
            // Not a number, or the logarithm of nothing.
            .filter(|db| !db.is_nan())
            .unwrap_or(DEFAULT_METRONOME_DB)
            .clamp(*METRONOME_DB.start(), *METRONOME_DB.end())
    }

    /// The bars to count in, within their range whatever the file says.
    pub fn bars_counted_in(&self) -> u32 {
        self.count_in_bars
            .clamp(*COUNT_IN_BARS.start(), *COUNT_IN_BARS.end())
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            library_folders: Vec::new(),
            models_dir: None,
            cache_dir: None,
            setup_completed: false,
            sidebar_collapsed: false,
            library_order: "artist".into(),
            arrow_step: "bar".into(),
            drum_notes: "general-midi".into(),
            last_song: None,
            separation: SeparationSettings::default(),
            analysis: AnalysisSettings::default(),
            audio: AudioSettings::default(),
            queue: QueueSettings::default(),
            shortcuts: BTreeMap::new(),
        }
    }
}

impl Default for SeparationSettings {
    fn default() -> Self {
        Self {
            default_model: "htdemucs_6s".into(),
            device: "auto".into(),
            download_models: "on_demand".into(),
            models_base_url: Some(DEFAULT_MODELS_URL.into()),
            stem_format: "flac".into(),
            stem_kbps: 192,
        }
    }
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            output_device: "default".into(),
            metronome: false,
            metronome_db: Some(DEFAULT_METRONOME_DB),
            metronome_percent: None,
            count_in: false,
            count_in_bars: 1,
        }
    }
}

impl Settings {
    /// The one fixed location: `settings.toml` in [`config_dir`].
    pub fn default_path() -> PathBuf {
        config_dir().join("settings.toml")
    }

    /// Loads settings, falling back to defaults if the file does not exist.
    #[profiling::function]
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut settings: Settings =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                // From here on the volume of the metronome is in dB, wherever it came from.
                settings.audio.metronome_db = Some(settings.audio.click_db());
                settings.audio.metronome_percent = None;
                Ok(settings)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    #[profiling::function]
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The library database: the list of music files, which a scan makes again.
    pub fn db_path(&self) -> PathBuf {
        self.cache_dir
            .clone()
            .unwrap_or_else(cache_dir)
            .join("library.db")
    }

    pub fn models_dir(&self) -> PathBuf {
        self.models_dir.clone().unwrap_or_else(default_models_dir)
    }

    /// The folders of music files, without where their song data is.
    pub fn library_paths(&self) -> Vec<PathBuf> {
        self.library_folders
            .iter()
            .map(|f| f.path.clone())
            .collect()
    }

    /// Adds a library folder, with its song data in the default place. False if it is one
    /// already.
    pub fn add_library_folder(&mut self, path: PathBuf) -> bool {
        let new = !self.library_folders.iter().any(|f| f.path == path);
        if new {
            self.library_folders.push(LibraryFolder::new(path));
        }
        new
    }
}

/// Free space on the filesystem that holds `path` (or its nearest existing ancestor).
pub fn free_space(path: &Path) -> Option<u64> {
    let mut p = path;
    loop {
        if p.exists() {
            return fs4::available_space(p).ok();
        }
        p = p.parent()?;
    }
}

/// True if `dir` exists or can be created, and a file can be written into it.
pub fn is_writable_dir(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".stem-separator-write-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    std::fs::remove_file(&probe).ok();
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_partial_files() {
        let dir = std::env::temp_dir().join(format!("stem-settings-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let mut s = Settings::default();
        s.library_folders.push(LibraryFolder::new("/music"));
        s.library_folders.push(LibraryFolder {
            path: "/more".into(),
            stems_dir: Some("/big disk/stems".into()),
        });
        s.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded.library_folders, s.library_folders);
        assert_eq!(
            loaded.library_folders[0].stems_dir(),
            PathBuf::from("/music/stems")
        );
        assert_eq!(
            loaded.library_folders[1].stems_dir(),
            PathBuf::from("/big disk/stems")
        );
        // A folder with its stems in the default place is written as its path alone, as
        // every folder was before; the models folder only if one was chosen.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"/music\","), "{text}");
        assert!(!text.contains("models_dir") && !text.contains("data_dir"));
        assert_eq!(loaded.models_dir(), default_models_dir());

        // A file from before each library folder had its own stems folder: what it says
        // about the one data folder of then is passed over.
        std::fs::write(&path, "data_dir = \"/x\"\nlibrary_folders = [\"/music\"]\n").unwrap();
        let partial = Settings::load(&path).unwrap();
        assert_eq!(partial.library_paths(), vec![PathBuf::from("/music")]);
        assert_eq!(partial.models_dir(), default_models_dir());
        assert_eq!(partial.separation.default_model, "htdemucs_6s");
        assert_eq!(partial.audio.metronome_db, Some(DEFAULT_METRONOME_DB));
        assert_eq!(partial.audio.count_in_bars, 1);
        // Numbers out of range in the file are brought into it.
        std::fs::write(&path, "[audio]\nmetronome_db = 12.5\ncount_in_bars = 0\n").unwrap();
        let odd = Settings::load(&path).unwrap();
        assert_eq!(
            (odd.audio.click_db(), odd.audio.bars_counted_in()),
            (0.0, 1)
        );
        std::fs::write(&path, "[audio]\nmetronome_db = -90\n").unwrap();
        assert_eq!(Settings::load(&path).unwrap().audio.click_db(), -36.0);
        std::fs::write(&path, "[audio]\nmetronome_db = nan\n").unwrap();
        assert_eq!(Settings::load(&path).unwrap().audio.click_db(), -6.0);
        // A file with the volume in percent, as it was for a short while, keeps its
        // loudness (the level was the square of the percentage): 70 % is -6 dB, half is
        // -12 dB. Nothing comes out silent or louder than full.
        for (percent, db) in [
            (70, -6.0),
            (50, -12.0),
            (100, 0.0),
            (10, -36.0),
            (0, -36.0),
            (400, 0.0),
        ] {
            std::fs::write(&path, format!("[audio]\nmetronome_volume = {percent}\n")).unwrap();
            let old = Settings::load(&path).unwrap();
            assert_eq!(old.audio.click_db(), db, "{percent} %");
            // Saved again, the file holds dB only.
            old.save(&path).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains("metronome_db") && !text.contains("metronome_volume"));
            assert_eq!(Settings::load(&path).unwrap().audio.click_db(), db);
        }
        // dB wins over a percent value left in the file.
        std::fs::write(
            &path,
            "[audio]\nmetronome_volume = 100\nmetronome_db = -20.5\n",
        )
        .unwrap();
        assert_eq!(Settings::load(&path).unwrap().audio.click_db(), -20.5);
        std::fs::write(&path, "data_dir = \"/x\"\n").unwrap();
        assert_eq!(
            partial.separation.models_base_url.as_deref(),
            Some(DEFAULT_MODELS_URL)
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
