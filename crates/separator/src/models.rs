use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Written by `tools/export/export.py` next to the exported `.onnx` files.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelManifest {
    pub name: String,
    pub sources: Vec<String>,
    pub sample_rate: u32,
    pub channels: usize,
    pub segment_samples: usize,
    pub nfft: usize,
    pub hop: usize,
    pub files: Vec<ModelFile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelFile {
    pub file: String,
    pub sha256: String,
    pub size: u64,
    /// Per-source weight of this sub-model when several are averaged (htdemucs_ft).
    pub weights: Vec<f32>,
}

impl ModelManifest {
    pub fn load(models_dir: &Path, name: &str) -> Result<Self> {
        let path = models_dir.join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// True if the manifest and every model file exist with the right size.
    pub fn is_installed(models_dir: &Path, name: &str) -> bool {
        let Ok(m) = Self::load(models_dir, name) else {
            return false;
        };
        m.files.iter().all(|f| {
            std::fs::metadata(models_dir.join(&f.file))
                .map(|md| md.len() == f.size)
                .unwrap_or(false)
        })
    }

    pub fn file_paths(&self, models_dir: &Path) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|f| models_dir.join(&f.file))
            .collect()
    }
}

pub fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Names of the models installed in `models_dir`.
pub fn installed_models(models_dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(models_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && ModelManifest::is_installed(models_dir, stem)
            {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    names
}

/// Copies a model (manifest + files) from a local export directory into `models_dir`,
/// verifying checksums.
pub fn install_from_dir(src_dir: &Path, models_dir: &Path, name: &str) -> Result<()> {
    let manifest = ModelManifest::load(src_dir, name)?;
    std::fs::create_dir_all(models_dir)?;
    for f in &manifest.files {
        let src = src_dir.join(&f.file);
        let got = sha256_file(&src)?;
        if got != f.sha256 {
            bail!("checksum mismatch for {}", src.display());
        }
        std::fs::copy(&src, models_dir.join(&f.file))?;
    }
    std::fs::copy(
        src_dir.join(format!("{name}.json")),
        models_dir.join(format!("{name}.json")),
    )?;
    Ok(())
}

/// The size of an installed model's files in bytes; 0 if it is not installed.
pub fn installed_size(models_dir: &Path, name: &str) -> u64 {
    match ModelManifest::load(models_dir, name) {
        Ok(m) if ModelManifest::is_installed(models_dir, name) => m.total_size(),
        _ => 0,
    }
}

/// Deletes an installed model: its files and its manifest. It can be fetched again from the
/// model source. Nothing happens if it is not installed.
pub fn remove_model(models_dir: &Path, name: &str) -> Result<()> {
    let Ok(manifest) = ModelManifest::load(models_dir, name) else {
        return Ok(());
    };
    for file in manifest.file_paths(models_dir) {
        // A file name in a manifest stays inside the models folder.
        if file.parent() == Some(models_dir) {
            remove_if_there(&file)?;
        }
    }
    remove_if_there(&models_dir.join(format!("{name}.json")))
}

fn remove_if_there(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("deleting {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// A model the app knows how to offer.
pub struct CatalogEntry {
    pub name: &'static str,
    pub description: &'static str,
    /// Approximate download size in bytes.
    pub approx_size: u64,
    /// How many stems a separation model makes; 0 for a model that separates nothing.
    pub tracks: u8,
    /// What the model is the choice for among those with as many tracks ("Speed",
    /// "Quality"), or empty if it is the only one.
    pub focus: &'static str,
}

pub const CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        name: "htdemucs",
        description: "Drums, bass, vocals, other. Fast.",
        approx_size: 175_000_000,
        tracks: 4,
        focus: "Speed",
    },
    CatalogEntry {
        name: "htdemucs_ft",
        description: "Same four stems, fine-tuned. Better quality, about 4× slower.",
        approx_size: 700_000_000,
        tracks: 4,
        focus: "Quality",
    },
    CatalogEntry {
        name: "htdemucs_6s",
        description: "Adds guitar and piano stems (piano quality is limited). The default.",
        approx_size: 115_000_000,
        tracks: 6,
        focus: "",
    },
];

/// Models the song analysis uses; installed like the separation models but never chosen
/// as one.
/// The lyrics model. The number counts the formats its files have had: when the app can no
/// longer run the files of the last one, the model gets a new name, so that an old one
/// simply counts as not downloaded.
pub const LYRICS_MODEL: &str = "whisper-2";

/// Names models had before: nothing reads them any more. Removed from the models folder
/// once their successor is there ([`remove_retired_models`]).
const RETIRED_MODELS: &[&str] = &["whisper"];

/// Deletes the models of earlier versions of the app that this one cannot run.
pub fn remove_retired_models(models_dir: &Path) -> Result<()> {
    RETIRED_MODELS
        .iter()
        .try_for_each(|name| remove_model(models_dir, name))
}

pub const ANALYSIS_MODELS: &[CatalogEntry] = &[
    CatalogEntry {
        name: "beat_this",
        description: "Beat tracking, for the detected tempo map. Used by the song analysis.",
        approx_size: 85_000_000,
        tracks: 0,
        focus: "",
    },
    CatalogEntry {
        name: LYRICS_MODEL,
        description: "Lyrics with word timing, read from the vocal stem. Large; only needed for lyrics.",
        approx_size: 760_000_000,
        tracks: 0,
        focus: "",
    },
    // DrumSep (MDX23C) by aufr33 and jarredou. Their own address for it is gone and the
    // copies that exist name different licences or none: to be settled, and the model
    // named with its authors and licence wherever the app's models are, before the
    // exported model is published.
    CatalogEntry {
        name: crate::drum_split::MODEL_NAME,
        description: "Splits the drums into kick, snare, toms, hi-hat, ride and crash, so the drum hits are told apart much better. Large; without it there are no toms and no ride.",
        approx_size: 472_000_000,
        tracks: 0,
        focus: "",
    },
];

/// Every model the app can install.
pub fn all_models() -> impl Iterator<Item = &'static CatalogEntry> {
    CATALOG.iter().chain(ANALYSIS_MODELS)
}

/// True if `source` is an http(s) URL rather than a local folder.
pub fn is_url(source: &str) -> bool {
    source.starts_with("http://") || source.starts_with("https://")
}
